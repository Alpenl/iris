use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

pub fn is_valid_hex_color(s: &str) -> bool {
    s.strip_prefix('#')
        .is_some_and(|h| (h.len() == 6 || h.len() == 8) && h.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Semantic host token (`white`, `muted`, `dim`, `dark`, `accent`) or arbitrary
/// `#RRGGBB` / `#RRGGBBAA` hex colour.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Color {
    #[default]
    White,
    Muted,
    Dim,
    Dark,
    Accent,
    Hex(String),
}

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Color::White => serializer.serialize_str("white"),
            Color::Muted => serializer.serialize_str("muted"),
            Color::Dim => serializer.serialize_str("dim"),
            Color::Dark => serializer.serialize_str("dark"),
            Color::Accent => serializer.serialize_str("accent"),
            Color::Hex(hex) => serializer.serialize_str(hex),
        }
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl de::Visitor<'_> for Visitor {
            type Value = Color;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("white, muted, dim, dark, accent, or #RRGGBB[AA]")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                match v {
                    "white" | "text" => Ok(Color::White),
                    "muted" => Ok(Color::Muted),
                    "dim" => Ok(Color::Dim),
                    "dark" | "panel" => Ok(Color::Dark),
                    "accent" => Ok(Color::Accent),
                    hex if is_valid_hex_color(hex) => Ok(Color::Hex(hex.to_string())),
                    _ => Err(E::custom("invalid color token or hex string")),
                }
            }
        }
        deserializer.deserialize_str(Visitor)
    }
}

/// Visual theme polarity hint for built-in and plugin themes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

/// Global control density multiplier hint for themes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlDensity {
    Compact,
    #[default]
    Standard,
    Comfortable,
}

/// Suggested host chrome layout style hint for visual themes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChromeStyle {
    #[default]
    Standard,
    Floating,
    DualRow,
    Minimal,
}

/// Declarative titlebar presentation mode for [`UiShellSpec`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitlebarMode {
    Docked,
    OverlayHover,
    Hidden,
}

/// Declarative playback dock presentation mode for [`UiShellSpec`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockMode {
    Docked,
    FloatingAutoHide,
    BottomHover,
    Hidden,
}

/// Placement of host navigation/settings entries inside the sidebar when titlebar is hidden.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarEntryPlacement {
    Auto,
    Top,
    Bottom,
    Hidden,
}

/// Typed aspect-ratio mode for `HostCommand::SetAspect` and `PresetPlaybackSpec` (never raw mpv strings).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AspectMode {
    #[default]
    Original,
    Ratio16x9,
    Ratio4x3,
    Ratio21x9,
    FillCrop,
}

/// Typed playback queue ordering policy for `HostCommand::SetQueueOrder` and `HostEvent::QueueChanged`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueOrder {
    #[default]
    Sequential,
    RepeatAll,
    Shuffle,
}

/// Typed sidebar navigation tab for `HostCommand::FocusSidebar`, `HostEvent::WorkspaceChanged`,
/// and `PresetLayoutSpec`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarTab {
    #[default]
    Files,
    Sources,
    Queue,
    Plugins,
}

/// Typed safe audio EQ preset for `HostCommand::SetAudioEqPreset` and `PresetPlaybackSpec`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioEqPreset {
    #[default]
    Flat,
    Voice,
    BassBoost,
    Cinema,
    LateNight,
}

/// Typed speaker channel downmix policy for `HostCommand::SetAudioChannels` and `PresetPlaybackSpec`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioChannelsMode {
    #[default]
    AutoSafe,
    Stereo,
    Mono,
}

/// Typed video deinterlacing mode for `HostCommand::SetDeinterlace` and `PresetPlaybackSpec`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeinterlaceMode {
    #[default]
    Auto,
    Yes,
    No,
}

/// `serde`-only forward-compatible optional enum deserializer:
/// - `null` or omitted -> `Ok(None)`
/// - known variant string -> `Ok(Some(v))`
/// - unknown future string -> `Ok(None)` (degrades safely without failing theme load)
/// - non-string JSON value (number/bool/array/object) -> `Err`
pub(crate) fn deserialize_opt_enum_or_none<'de, D, T>(
    deserializer: D,
) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: for<'a> Deserialize<'a>,
{
    struct OptEnumVisitor<T>(std::marker::PhantomData<T>);
    impl<'de, T: for<'a> Deserialize<'a>> de::Visitor<'de> for OptEnumVisitor<T> {
        type Value = Option<T>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a string or null")
        }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D2: Deserializer<'de>>(
            self,
            deserializer: D2,
        ) -> Result<Self::Value, D2::Error> {
            deserializer.deserialize_str(StrOrNoneVisitor(std::marker::PhantomData))
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            Ok(T::deserialize(de::value::StrDeserializer::<de::value::Error>::new(v)).ok())
        }
    }
    struct StrOrNoneVisitor<T>(std::marker::PhantomData<T>);
    impl<T: for<'a> Deserialize<'a>> de::Visitor<'_> for StrOrNoneVisitor<T> {
        type Value = Option<T>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a string")
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            Ok(T::deserialize(de::value::StrDeserializer::<de::value::Error>::new(v)).ok())
        }
    }
    deserializer.deserialize_option(OptEnumVisitor(std::marker::PhantomData))
}

/// Declarative window shell layout overrides attached to [`UiThemeSpec`].
/// Unknown cosmetic fields are ignored for forward compatibility (never uses `skip_serializing_if`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiShellSpec {
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub titlebar: Option<TitlebarMode>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub dock: Option<DockMode>,
    /// Hides structural divider lines across host chrome (titlebar/dock borders),
    /// sidebar sections/edges, and dock control-group vertical separators while preserving spacing.
    pub hide_dividers: Option<bool>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub sidebar_entries: Option<SidebarEntryPlacement>,
    pub viewport_drag_window: Option<bool>,
    pub fit_window_to_video: Option<bool>,
    pub sidebar_width: Option<f32>,
    pub floating_dock_max_width: Option<f32>,
    pub dock_margin: Option<f32>,
}

/// Runtime visual theme palette (`#RRGGBB` / `#RRGGBBAA`), component colours,
/// layout metrics, typography hints, declarative shell overrides, and validated static SVG icons.
/// Unknown cosmetic fields are tolerated under host open-key decoding (never uses `skip_serializing_if`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiThemeSpec {
    pub name: Option<String>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub mode: Option<ThemeMode>,
    pub window_bg: Option<String>,
    pub panel: Option<String>,
    pub hover: Option<String>,
    pub selected: Option<String>,
    pub line: Option<String>,
    pub line_strong: Option<String>,
    pub text: Option<String>,
    pub text_muted: Option<String>,
    pub text_dim: Option<String>,
    pub text_faint: Option<String>,
    pub accent: Option<String>,
    pub accent_text: Option<String>,
    pub danger: Option<String>,
    pub overlay: Option<String>,
    pub scrim: Option<String>,
    // Component-level color overrides (Theme v2)
    pub titlebar_bg: Option<String>,
    pub dock_bg: Option<String>,
    pub sidebar_bg: Option<String>,
    pub card_bg: Option<String>,
    pub timeline_track: Option<String>,
    pub timeline_buffer: Option<String>,
    pub timeline_fill: Option<String>,
    pub timeline_ab: Option<String>,
    pub timeline_marker: Option<String>,
    // Metrics & typography
    pub titlebar_height: Option<f32>,
    pub dock_height: Option<f32>,
    pub row_height: Option<f32>,
    pub corner_radius: Option<f32>,
    pub corner_radius_md: Option<f32>,
    pub corner_radius_sm: Option<f32>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub density: Option<ControlDensity>,
    #[serde(deserialize_with = "deserialize_opt_enum_or_none")]
    pub preferred_chrome_style: Option<ChromeStyle>,
    pub shell: Option<UiShellSpec>,
    pub ui_font: Option<String>,
    pub mono_font: Option<String>,
    /// Safe static SVG icon overrides keyed by host icon name (e.g. `"play"`, `"pause"`).
    pub icons: BTreeMap<String, String>,
}

use crate::source::RemoteResource;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ButtonSpec {
    pub label: String,
    pub action_id: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub accent: bool,
    #[serde(default)]
    pub color: Option<Color>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub tooltip: Option<String>,
}

/// Unified interactive widget tree used inside both [`SidebarPanel`] and [`PluginModal`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Widget {
    Label {
        text: String,
        #[serde(default)]
        muted: bool,
        #[serde(default)]
        mono: bool,
        #[serde(default)]
        color: Option<Color>,
        #[serde(default)]
        size: Option<f32>,
        #[serde(default)]
        bold: bool,
    },
    Stat {
        label: String,
        value: String,
        #[serde(default)]
        accent: bool,
        #[serde(default)]
        color: Option<Color>,
    },
    Progress {
        label: String,
        ratio: f32,
        #[serde(default)]
        color: Option<Color>,
        #[serde(default)]
        value_text: Option<String>,
        #[serde(default)]
        height: Option<f32>,
    },
    Slider {
        id: String,
        label: String,
        value: f64,
        min: f64,
        max: f64,
        #[serde(default = "default_slider_step")]
        step: f64,
        #[serde(default)]
        unit: Option<String>,
        action_id: String,
    },
    Button {
        label: String,
        action_id: String,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        accent: bool,
        #[serde(default)]
        color: Option<Color>,
        #[serde(default)]
        disabled: bool,
        #[serde(default)]
        tooltip: Option<String>,
    },
    ButtonGroup {
        buttons: Vec<ButtonSpec>,
    },
    Input {
        id: String,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        value: String,
        #[serde(default)]
        placeholder: String,
        #[serde(default)]
        secret: bool,
        /// Optional `action_id` fired immediately on Enter in sidebar mode.
        #[serde(default)]
        action_id: Option<String>,
    },
    Toggle {
        id: String,
        label: String,
        #[serde(default)]
        checked: bool,
        #[serde(default)]
        action_id: Option<String>,
    },
    Select {
        id: String,
        #[serde(default)]
        label: Option<String>,
        selected: String,
        options: Vec<SelectOption>,
        #[serde(default)]
        action_id: Option<String>,
    },
    ListItem {
        id: String,
        title: String,
        #[serde(default)]
        subtitle: Option<String>,
        #[serde(default)]
        badge: Option<String>,
        #[serde(default)]
        active: bool,
        action_id: String,
        #[serde(default)]
        thumbnail: Option<RemoteResource>,
        #[serde(default)]
        badge_color: Option<Color>,
        #[serde(default)]
        secondary_action: Option<ButtonSpec>,
    },
    /// Monochrome 2D pixel grid (`rows` of `'1'`/`'0'` or `'#'`/`' '`), e.g. for QR codes or patterns.
    PixelGrid {
        #[serde(default)]
        label: String,
        rows: Vec<String>,
        #[serde(default)]
        copy_text: Option<String>,
        #[serde(default)]
        caption: Option<String>,
    },
    Link {
        label: String,
        url: String,
        #[serde(default)]
        button_text: Option<String>,
    },
    /// Horizontal layout group (host enforces container nesting depth `<= 4`).
    Row {
        #[serde(default)]
        children: Vec<Widget>,
        #[serde(default)]
        gap: Option<f32>,
        #[serde(default)]
        wrap: bool,
    },
    /// Vertical layout group (host enforces container nesting depth `<= 4`).
    Column {
        #[serde(default)]
        children: Vec<Widget>,
        #[serde(default)]
        gap: Option<f32>,
    },
    /// Styled container card (host enforces container nesting depth `<= 4`).
    Card {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        children: Vec<Widget>,
        #[serde(default)]
        bg: Option<Color>,
        #[serde(default)]
        border: Option<Color>,
        #[serde(default)]
        accent: bool,
    },
    /// Custom-colored chip or clickable tag.
    Badge {
        text: String,
        #[serde(default)]
        color: Option<Color>,
        #[serde(default)]
        bg: Option<Color>,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        action_id: Option<String>,
    },
    /// Remote (`NetHttp`-gated) or validated static inline SVG image widget.
    Image {
        #[serde(default)]
        remote: Option<RemoteResource>,
        #[serde(default)]
        svg: Option<String>,
        #[serde(default)]
        width: Option<f32>,
        #[serde(default)]
        height: Option<f32>,
        #[serde(default)]
        aspect_ratio: Option<f32>,
        #[serde(default)]
        radius: Option<f32>,
        #[serde(default)]
        caption: Option<String>,
        #[serde(default)]
        action_id: Option<String>,
    },
    Divider,
}

fn default_slider_step() -> f64 {
    1.0
}

/// Host-managed periodic action dispatch attached to a visible [`SidebarPanel`] or [`PluginModal`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewTimer {
    /// Dispatch interval in milliseconds (host-enforced bounds: `250..=300_000`).
    pub interval_ms: u32,
    pub action_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarSection {
    pub heading: String,
    #[serde(default)]
    pub widgets: Vec<Widget>,
    #[serde(default)]
    pub collapsible: bool,
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarPanel {
    pub title: String,
    #[serde(default)]
    pub sections: Vec<SidebarSection>,
    #[serde(default)]
    pub timer: Option<ViewTimer>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginModal {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub widgets: Vec<Widget>,
    #[serde(default)]
    pub submit_label: Option<String>,
    #[serde(default)]
    pub cancel_label: Option<String>,
    #[serde(default)]
    pub timer: Option<ViewTimer>,
    #[serde(default)]
    pub width: Option<f32>,
    #[serde(default)]
    pub max_height: Option<f32>,
    #[serde(default)]
    pub hide_footer: bool,
}

/// Compact badge rendered inside the control bar status slot (`Permission::UiStatus`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusBadge {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub tooltip: Option<String>,
    #[serde(default)]
    pub accent: bool,
    #[serde(default)]
    pub action_id: Option<String>,
    #[serde(default)]
    pub color: Option<Color>,
}

/// Custom button contributed onto the main control bar (`Permission::UiToolbar`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolbarButton {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub tooltip: Option<String>,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub accent: bool,
    pub action_id: String,
    #[serde(default)]
    pub color: Option<Color>,
}

#[cfg(test)]
mod tests {
    use super::{
        ButtonSpec, ChromeStyle, Color, DockMode, PluginModal, SidebarEntryPlacement,
        SidebarSection, TitlebarMode, UiShellSpec, UiThemeSpec, Widget,
    };
    use crate::source::RemoteResource;
    use crate::v2::Id;

    #[test]
    fn theme_spec_supports_minimal_shell_and_forward_compat_enum_degradation() {
        let spec: UiThemeSpec = serde_json::from_str(
            r##"{
                "name": "Slate",
                "danger": "#F87171",
                "accent_text": "#0B0C0E",
                "corner_radius": 12.0,
                "corner_radius_md": 8.0,
                "corner_radius_sm": 4.0,
                "preferred_chrome_style": "minimal",
                "shell": {
                    "titlebar": "hidden",
                    "dock": "bottom_hover",
                    "hide_dividers": true,
                    "sidebar_entries": "bottom",
                    "viewport_drag_window": true,
                    "fit_window_to_video": true,
                    "sidebar_width": 280.0,
                    "floating_dock_max_width": 0.0,
                    "dock_margin": 0.0,
                    "future_shell_opt": "ignored"
                },
                "future_theme_opt": 123
            }"##,
        )
        .unwrap();
        assert_eq!(spec.danger.as_deref(), Some("#F87171"));
        assert_eq!(spec.accent_text.as_deref(), Some("#0B0C0E"));
        assert_eq!(spec.corner_radius_md, Some(8.0));
        assert_eq!(spec.corner_radius_sm, Some(4.0));
        assert_eq!(spec.preferred_chrome_style, Some(ChromeStyle::Minimal));
        assert_eq!(
            spec.shell,
            Some(UiShellSpec {
                titlebar: Some(TitlebarMode::Hidden),
                dock: Some(DockMode::BottomHover),
                hide_dividers: Some(true),
                sidebar_entries: Some(SidebarEntryPlacement::Bottom),
                viewport_drag_window: Some(true),
                fit_window_to_video: Some(true),
                sidebar_width: Some(280.0),
                floating_dock_max_width: Some(0.0),
                dock_margin: Some(0.0),
            })
        );
        assert_eq!(
            serde_json::to_string(&[
                ChromeStyle::Standard,
                ChromeStyle::Floating,
                ChromeStyle::DualRow,
                ChromeStyle::Minimal,
            ])
            .unwrap(),
            r#"["standard","floating","dual_row","minimal"]"#
        );

        // Unknown visual/shell enum strings degrade safely to None.
        let future_enums: UiThemeSpec = serde_json::from_str(
            r#"{
                "mode": "oled_future",
                "density": "ultra_dense",
                "preferred_chrome_style": "glass_v3",
                "shell": {
                    "titlebar": "pill_future",
                    "dock": "orbit_future",
                    "sidebar_entries": "corner_future"
                }
            }"#,
        )
        .unwrap();
        assert_eq!(future_enums.mode, None);
        assert_eq!(future_enums.density, None);
        assert_eq!(future_enums.preferred_chrome_style, None);
        assert_eq!(future_enums.shell, Some(UiShellSpec::default()));

        // Explicit null on optional enums also decodes cleanly to None.
        let nulls: UiThemeSpec = serde_json::from_str(
            r#"{"mode":null,"density":null,"preferred_chrome_style":null,"shell":{"titlebar":null,"dock":null,"sidebar_entries":null}}"#,
        )
        .unwrap();
        assert_eq!(nulls.mode, None);
        assert_eq!(nulls.shell, Some(UiShellSpec::default()));

        // Non-string types on optional enums are still strictly rejected.
        assert!(serde_json::from_str::<UiThemeSpec>(r#"{"mode": 123}"#).is_err());
        assert!(
            serde_json::from_str::<UiThemeSpec>(r#"{"preferred_chrome_style": true}"#).is_err()
        );
        assert!(serde_json::from_str::<UiShellSpec>(r#"{"titlebar": ["hidden"]}"#).is_err());
    }

    #[test]
    fn list_item_thumbnail_and_additive_widgets_roundtrip_and_stay_backwards_compatible() {
        let legacy_json =
            r#"{"kind":"list_item","id":"ep1","title":"Episode 1","action_id":"play_ep1"}"#;
        let legacy: Widget = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(
            legacy,
            Widget::ListItem {
                id: "ep1".into(),
                title: "Episode 1".into(),
                subtitle: None,
                badge: None,
                active: false,
                action_id: "play_ep1".into(),
                thumbnail: None,
                badge_color: None,
                secondary_action: None,
            }
        );

        let with_thumb = Widget::ListItem {
            id: "ep2".into(),
            title: "Episode 2".into(),
            subtitle: Some("1080p".into()),
            badge: Some("NEW".into()),
            active: true,
            action_id: "play_ep2".into(),
            thumbnail: Some(RemoteResource {
                url: "https://cdn.example.com/thumb.jpg".into(),
                headers: vec![("Referer".into(), "https://example.com/".into())],
                origin_grant: Some(Id(42)),
            }),
            badge_color: Some(Color::Accent),
            secondary_action: Some(ButtonSpec {
                label: "Queue".into(),
                action_id: "queue_ep2".into(),
                icon: Some("plus".into()),
                accent: false,
                color: Some(Color::Muted),
                disabled: false,
                tooltip: Some("Add to queue".into()),
            }),
        };
        let encoded = serde_json::to_string(&with_thumb).unwrap();
        let decoded: Widget = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, with_thumb);

        // New layout/media widgets and modal/section fields round-trip cleanly.
        let modal = PluginModal {
            id: "demo".into(),
            title: "Demo".into(),
            subtitle: None,
            widgets: vec![
                Widget::Row {
                    children: vec![
                        Widget::Badge {
                            text: "4K".into(),
                            color: Some(Color::White),
                            bg: Some(Color::Hex("#3B82F6".into())),
                            icon: None,
                            action_id: None,
                        },
                        Widget::Image {
                            remote: None,
                            svg: Some("<svg/>".into()),
                            width: Some(32.0),
                            height: Some(32.0),
                            aspect_ratio: None,
                            radius: Some(4.0),
                            caption: Some("Logo".into()),
                            action_id: None,
                        },
                    ],
                    gap: Some(6.0),
                    wrap: true,
                },
                Widget::Card {
                    title: Some("Stats".into()),
                    children: vec![Widget::Column {
                        children: vec![Widget::Divider],
                        gap: Some(4.0),
                    }],
                    bg: Some(Color::Dark),
                    border: None,
                    accent: true,
                },
            ],
            submit_label: None,
            cancel_label: None,
            timer: None,
            width: Some(640.0),
            max_height: Some(600.0),
            hide_footer: true,
        };
        let modal_roundtrip: PluginModal =
            serde_json::from_str(&serde_json::to_string(&modal).unwrap()).unwrap();
        assert_eq!(modal_roundtrip, modal);

        let section: SidebarSection =
            serde_json::from_str(r#"{"heading":"Info","collapsible":true,"collapsed":true}"#)
                .unwrap();
        assert!(section.collapsible && section.collapsed);

        // Strict deny_unknown_fields on both ListItem and nested RemoteResource.
        assert!(
            serde_json::from_str::<Widget>(
                r#"{"kind":"list_item","id":"ep3","title":"Ep 3","action_id":"play","thumbnail":{"url":"https://cdn.example.com/a.jpg","origin_grant":null,"extra":1}}"#,
            )
            .is_err()
        );
    }
}
