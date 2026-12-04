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
}

/// Runtime visual theme palette (`#RRGGBB` / `#RRGGBBAA`), component colours,
/// layout metrics, typography hints, and validated static SVG icon overrides.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiThemeSpec {
    pub name: Option<String>,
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
    pub density: Option<ControlDensity>,
    pub preferred_chrome_style: Option<ChromeStyle>,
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
    },
    Stat {
        label: String,
        value: String,
        #[serde(default)]
        accent: bool,
    },
    Progress {
        label: String,
        ratio: f32,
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
    Divider,
}

fn default_slider_step() -> f64 {
    1.0
}

/// Host-managed periodic action dispatch attached to a visible [`SidebarPanel`] or [`PluginModal`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewTimer {
    /// Dispatch interval in milliseconds (host-enforced bounds: `1000..=300_000`).
    pub interval_ms: u32,
    pub action_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarSection {
    pub heading: String,
    #[serde(default)]
    pub widgets: Vec<Widget>,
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
}

#[cfg(test)]
mod tests {
    use super::{ChromeStyle, UiThemeSpec, Widget};
    use crate::source::RemoteResource;
    use crate::v2::Id;

    #[test]
    fn theme_spec_supports_danger_and_preferred_chrome_style_and_rejects_border_width() {
        let spec: UiThemeSpec = serde_json::from_str(
            r##"{"name":"Amber","danger":"#F87171","preferred_chrome_style":"dual_row"}"##,
        )
        .unwrap();
        assert_eq!(spec.danger.as_deref(), Some("#F87171"));
        assert_eq!(spec.preferred_chrome_style, Some(ChromeStyle::DualRow));
        assert_eq!(
            serde_json::to_string(&[
                ChromeStyle::Standard,
                ChromeStyle::Floating,
                ChromeStyle::DualRow,
            ])
            .unwrap(),
            r#"["standard","floating","dual_row"]"#
        );
        assert!(serde_json::from_str::<UiThemeSpec>(r#"{"border_width":1.0}"#).is_err());
    }

    #[test]
    fn list_item_thumbnail_is_backwards_compatible_and_roundtrips() {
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
        };
        let encoded = serde_json::to_string(&with_thumb).unwrap();
        let decoded: Widget = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, with_thumb);

        // Strict deny_unknown_fields on both ListItem and nested RemoteResource.
        assert!(
            serde_json::from_str::<Widget>(
                r#"{"kind":"list_item","id":"ep3","title":"Ep 3","action_id":"play","thumbnail":{"url":"https://cdn.example.com/a.jpg","origin_grant":null,"extra":1}}"#,
            )
            .is_err()
        );
    }
}
