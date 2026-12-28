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
                    "white" => Ok(Color::White),
                    "muted" => Ok(Color::Muted),
                    "dim" => Ok(Color::Dim),
                    "dark" => Ok(Color::Dark),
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

/// Explicit structural layout direction for themes and declarative workbench containers.
///
/// Mirrors horizontal flow, start/end alignment, directional padding, and progress/slider
/// direction without relaxing Unicode bidi-control rejection (`is_bidi_control`) on strings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutDirection {
    #[default]
    Ltr,
    Rtl,
}

impl LayoutDirection {
    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::Rtl)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ltr => "ltr",
            Self::Rtl => "rtl",
        }
    }

    /// Infers natural layout direction from a BCP-47 locale tag's language or script subtag.
    pub fn from_locale_tag(tag: &str) -> Self {
        let mut parts = tag.trim().split(['-', '_']).filter(|s| !s.is_empty());
        let Some(lang) = parts.next() else {
            return Self::Ltr;
        };
        let mut explicit_script_rtl = None;
        for subtag in parts {
            if subtag.len() == 4 && subtag.bytes().all(|b| b.is_ascii_alphabetic()) {
                explicit_script_rtl = Some(
                    subtag.eq_ignore_ascii_case("Arab")
                        || subtag.eq_ignore_ascii_case("Hebr")
                        || subtag.eq_ignore_ascii_case("Syrc")
                        || subtag.eq_ignore_ascii_case("Thaa")
                        || subtag.eq_ignore_ascii_case("Nkoo"),
                );
                break;
            }
        }
        if let Some(is_rtl) = explicit_script_rtl {
            return if is_rtl { Self::Rtl } else { Self::Ltr };
        }
        if lang.eq_ignore_ascii_case("ar")
            || lang.eq_ignore_ascii_case("he")
            || lang.eq_ignore_ascii_case("iw")
            || lang.eq_ignore_ascii_case("fa")
            || lang.eq_ignore_ascii_case("ur")
            || lang.eq_ignore_ascii_case("yi")
            || lang.eq_ignore_ascii_case("ps")
            || lang.eq_ignore_ascii_case("sd")
            || lang.eq_ignore_ascii_case("ug")
            || lang.eq_ignore_ascii_case("dv")
        {
            Self::Rtl
        } else {
            Self::Ltr
        }
    }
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
    Browse,
    Playlist,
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

/// Declarative window shell layout overrides attached to [`UiThemeSpec`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiShellSpec {
    /// Hides structural divider lines across host chrome (titlebar/dock borders),
    /// sidebar sections/edges, and dock control-group vertical separators while preserving spacing.
    pub hide_dividers: Option<bool>,
    pub floating_dock_max_width: Option<f32>,
    pub dock_margin: Option<f32>,
}

/// Runtime visual theme palette (`#RRGGBB` / `#RRGGBBAA`), component colours,
/// layout metrics, typography hints, declarative shell overrides, and validated static SVG icons.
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
    pub accent_text: Option<String>,
    pub danger: Option<String>,
    pub overlay: Option<String>,
    pub scrim: Option<String>,
    // Component-level color overrides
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
    pub shell: Option<UiShellSpec>,
    pub ui_font: Option<String>,
    pub mono_font: Option<String>,
    /// Optional packaged read-only font assets (`assets/*.ttf` / `assets/*.otf`)
    /// keyed by slot (`"ui"` or `"mono"`), isolated per package/window (API `>= 0.1.5`).
    pub fonts: BTreeMap<String, String>,
    /// Optional structural layout direction (`"ltr"` | `"rtl"`, API `>= 0.1.5`).
    pub direction: Option<LayoutDirection>,
    /// Safe static SVG icon overrides keyed by host icon name (e.g. `"play"`, `"pause"`).
    pub icons: BTreeMap<String, String>,
}

/// Maximum number of inline SVG icon overrides permitted in a [`UiThemeSpec`].
pub const MAX_THEME_ICONS: usize = 128;

/// Validates a [`UiThemeSpec`] identically to the host loader (hex colors, finite metric
/// bounds, single-line fonts, text name, `<= 128` icon entries, and safe static inline SVGs).
pub fn validate_theme_spec(value: &UiThemeSpec) -> Result<(), &'static str> {
    if let Some(name) = &value.name {
        crate::manifest::validate_text(name, 128).map_err(|_| "invalid theme name")?;
    }
    for font in [&value.ui_font, &value.mono_font].into_iter().flatten() {
        crate::manifest::validate_single_line(font, 128).map_err(|_| "invalid theme font")?;
        if crate::font::is_reserved_scoped_font_family(font) {
            return Err("theme font uses reserved internal scoped prefix");
        }
    }
    if value.fonts.len() > crate::font::MAX_THEME_FONTS {
        return Err("too many theme fonts");
    }
    for (slot, asset_path) in &value.fonts {
        if !crate::font::is_valid_font_slot(slot)
            || !crate::font::is_safe_font_asset_path(asset_path)
        {
            return Err("invalid theme font asset");
        }
    }
    for color in [
        &value.window_bg,
        &value.panel,
        &value.hover,
        &value.selected,
        &value.line,
        &value.line_strong,
        &value.text,
        &value.text_muted,
        &value.text_dim,
        &value.text_faint,
        &value.accent,
        &value.accent_text,
        &value.danger,
        &value.overlay,
        &value.scrim,
        &value.titlebar_bg,
        &value.dock_bg,
        &value.sidebar_bg,
        &value.card_bg,
        &value.timeline_track,
        &value.timeline_buffer,
        &value.timeline_fill,
        &value.timeline_ab,
        &value.timeline_marker,
    ]
    .into_iter()
    .flatten()
    {
        if !is_valid_hex_color(color) {
            return Err("invalid theme hex color");
        }
    }
    for metric in [
        value.titlebar_height,
        value.dock_height,
        value.row_height,
        value.corner_radius,
        value.corner_radius_md,
        value.corner_radius_sm,
    ]
    .into_iter()
    .flatten()
    {
        let m = f64::from(metric);
        if !m.is_finite() || !(0.0..=512.0).contains(&m) {
            return Err("invalid theme metric");
        }
    }
    if let Some(shell) = &value.shell {
        if let Some(max_w) = shell.floating_dock_max_width {
            let w = f64::from(max_w);
            if !w.is_finite() || !(0.0..=4096.0).contains(&w) {
                return Err("invalid theme shell floating_dock_max_width");
            }
        }
        if let Some(margin) = shell.dock_margin {
            let m = f64::from(margin);
            if !m.is_finite() || !(0.0..=128.0).contains(&m) {
                return Err("invalid theme shell dock_margin");
            }
        }
    }
    if value.icons.len() > MAX_THEME_ICONS {
        return Err("too many theme icons");
    }
    for (icon_name, svg) in &value.icons {
        if !crate::is_valid_id(icon_name) {
            return Err("invalid theme icon name");
        }
        crate::svg::validate_safe_svg_str(svg).map_err(|_| "invalid theme icon SVG")?;
    }
    Ok(())
}

impl UiThemeSpec {
    pub fn validate(&self) -> Result<(), &'static str> {
        validate_theme_spec(self)
    }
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

/// Declarative visibility condition evaluated by the host against current modal form values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldCondition {
    /// Controlling form widget `id` (e.g. a `Select`, `Toggle`, or `Input` in the same modal).
    pub field: String,
    /// Widget is visible when the controlling field's current value matches any entry here.
    pub equals_any: Vec<String>,
}

impl FieldCondition {
    pub fn equals(field: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            equals_any: vec![value.into()],
        }
    }

    pub fn equals_any<V: Into<String>>(
        field: impl Into<String>,
        values: impl IntoIterator<Item = V>,
    ) -> Self {
        Self {
            field: field.into(),
            equals_any: values.into_iter().map(Into::into).collect(),
        }
    }

    /// Evaluates this condition against the controlling field's current string value.
    pub fn matches(&self, current_value: &str) -> bool {
        self.equals_any.iter().any(|v| v == current_value)
    }
}

/// Secondary form-submitting footer action declared on a [`PluginModal`].
/// Clicking it collects current visible form values and dispatches
/// `HostEvent::ModalSubmit` with `action: Some(id)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModalAction {
    pub id: String,
    pub label: String,
}

/// Optional status notice rendered in a [`PluginModal`] footer (e.g. connection probe result).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModalStatus {
    pub text: String,
    #[serde(default)]
    pub color: Option<Color>,
}

/// Unified interactive widget tree used inside both [`SidebarPanel`] and [`PluginModal`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Widget {
    RichText {
        id: String,
        content: crate::content::TextContent,
        #[serde(default)]
        max_lines: Option<u16>,
        #[serde(default)]
        expandable: bool,
    },
    Collection {
        id: String,
        data_key: String,
        #[serde(default)]
        scope: crate::content::ContentScope,
        /// Key of a row to keep in view as it changes, such as the line being
        /// spoken. Scrolling away from it stops this until it is back in view.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        follow: Option<String>,
    },
    TextArea {
        id: String,
        draft_key: String,
        #[serde(default)]
        initial: String,
        #[serde(default)]
        placeholder: String,
        #[serde(default = "min_rows")]
        min_rows: u8,
        #[serde(default = "max_rows")]
        max_rows: u8,
        #[serde(default = "max_chars")]
        max_chars: u32,
        submit_action: String,
        #[serde(default)]
        submit_keys: crate::content::SubmitKeys,
        #[serde(default)]
        /// Exact upload URL. Selecting files also requires upload_selection and net_http.
        attachments: Option<String>,
    },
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
        #[serde(default)]
        visible_when: Option<FieldCondition>,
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
    Document {
        id: String,
        label: String,
        #[serde(default)]
        placeholder: Option<String>,
        #[serde(default)]
        height: crate::TextAreaHeight,
        content: crate::TextAreaContent,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        markdown: Option<crate::MarkdownOptions>,
        #[serde(default)]
        visible_when: Option<FieldCondition>,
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
        #[serde(default)]
        visible_when: Option<FieldCondition>,
    },
    Toggle {
        id: String,
        label: String,
        #[serde(default)]
        checked: bool,
        #[serde(default)]
        action_id: Option<String>,
        #[serde(default)]
        visible_when: Option<FieldCondition>,
    },
    Select {
        id: String,
        #[serde(default)]
        label: Option<String>,
        selected: String,
        options: Vec<SelectOption>,
        #[serde(default)]
        action_id: Option<String>,
        #[serde(default)]
        visible_when: Option<FieldCondition>,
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
        #[serde(default)]
        visible_when: Option<FieldCondition>,
    },
    /// Vertical layout group (host enforces container nesting depth `<= 4`).
    Column {
        #[serde(default)]
        children: Vec<Widget>,
        #[serde(default)]
        gap: Option<f32>,
        #[serde(default)]
        visible_when: Option<FieldCondition>,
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
        #[serde(default)]
        visible_when: Option<FieldCondition>,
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

impl Widget {
    /// Returns the optional visibility condition attached to this widget.
    pub fn visible_when(&self) -> Option<&FieldCondition> {
        match self {
            Self::Label { visible_when, .. }
            | Self::Document { visible_when, .. }
            | Self::Input { visible_when, .. }
            | Self::Toggle { visible_when, .. }
            | Self::Select { visible_when, .. }
            | Self::Row { visible_when, .. }
            | Self::Column { visible_when, .. }
            | Self::Card { visible_when, .. } => visible_when.as_ref(),
            _ => None,
        }
    }
}

fn min_rows() -> u8 {
    2
}
fn max_rows() -> u8 {
    6
}
fn max_chars() -> u32 {
    4096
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
    pub secondary_actions: Vec<ModalAction>,
    #[serde(default)]
    pub status: Option<ModalStatus>,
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
    /// Prefer the right edge in the owning stream's portrait window, in toolbar order.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub portrait_rail: bool,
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
        ButtonSpec, Color, FieldCondition, ModalAction, ModalStatus, PluginModal, SidebarSection,
        SidebarTab, ThemeMode, UiShellSpec, UiThemeSpec, Widget,
    };
    use crate::source::RemoteResource;
    use crate::v2::Id;

    #[test]
    fn theme_spec_and_shell_are_strict_and_reject_removed_fields() {
        let spec: UiThemeSpec = serde_json::from_str(
            r##"{
                "name": "Slate",
                "mode": "dark",
                "danger": "#F87171",
                "accent_text": "#0B0C0E",
                "corner_radius": 12.0,
                "corner_radius_md": 8.0,
                "corner_radius_sm": 4.0,
                "shell": {
                    "hide_dividers": true,
                    "floating_dock_max_width": 840.0,
                    "dock_margin": 12.0
                }
            }"##,
        )
        .unwrap();
        assert_eq!(spec.mode, Some(ThemeMode::Dark));
        assert_eq!(spec.danger.as_deref(), Some("#F87171"));
        assert_eq!(spec.accent_text.as_deref(), Some("#0B0C0E"));
        assert_eq!(spec.corner_radius_md, Some(8.0));
        assert_eq!(spec.corner_radius_sm, Some(4.0));
        assert_eq!(
            spec.shell,
            Some(UiShellSpec {
                hide_dividers: Some(true),
                floating_dock_max_width: Some(840.0),
                dock_margin: Some(12.0),
            })
        );

        // Explicit null on optional enums decodes cleanly to None.
        let nulls: UiThemeSpec = serde_json::from_str(r#"{"mode":null,"shell":null}"#).unwrap();
        assert_eq!(nulls.mode, None);
        assert_eq!(nulls.shell, None);

        // Removed legacy fields, unknown keys, and unknown enum values are strictly rejected.
        for rejected in [
            r#"{"density":"compact"}"#,
            r#"{"preferred_chrome_style":"floating"}"#,
            r#"{"future_theme_opt":123}"#,
            r#"{"mode":"oled_future"}"#,
            r#"{"mode":123}"#,
            r#"{"shell":{"titlebar":"hidden"}}"#,
            r#"{"shell":{"dock":"bottom_hover"}}"#,
            r#"{"shell":{"sidebar_entries":"bottom"}}"#,
            r#"{"shell":{"viewport_drag_window":true}}"#,
            r#"{"shell":{"fit_window_to_video":true}}"#,
            r#"{"shell":{"sidebar_width":280.0}}"#,
            r#"{"shell":{"future_shell_opt":"ignored"}}"#,
        ] {
            assert!(
                serde_json::from_str::<UiThemeSpec>(rejected).is_err(),
                "expected rejection for {rejected}"
            );
        }

        // SidebarTab strictly supports browse / playlist only.
        assert_eq!(
            serde_json::to_string(&[SidebarTab::Browse, SidebarTab::Playlist]).unwrap(),
            r#"["browse","playlist"]"#
        );
        for legacy_tab in ["files", "sources", "queue", "plugins"] {
            let raw = format!(r#""{legacy_tab}""#);
            assert!(serde_json::from_str::<SidebarTab>(&raw).is_err());
        }

        // Legacy color aliases are strictly rejected.
        assert!(serde_json::from_str::<Color>(r#""text""#).is_err());
        assert!(serde_json::from_str::<Color>(r#""panel""#).is_err());
        assert_eq!(
            serde_json::from_str::<Color>(r#""white""#).unwrap(),
            Color::White
        );
        assert_eq!(
            serde_json::from_str::<Color>(r#""dark""#).unwrap(),
            Color::Dark
        );
    }

    #[test]
    fn widgets_modals_and_conditional_form_contracts_roundtrip() {
        let minimal_item: Widget = serde_json::from_str(
            r#"{"kind":"list_item","id":"ep1","title":"Episode 1","action_id":"play_ep1"}"#,
        )
        .unwrap();
        assert_eq!(
            minimal_item,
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

        let auth_basic = FieldCondition::equals("auth", "basic");
        let auth_any = FieldCondition::equals_any("auth", ["basic", "bearer"]);
        assert!(auth_basic.matches("basic"));
        assert!(!auth_basic.matches("bearer"));
        assert!(auth_any.matches("bearer"));
        assert!(!auth_any.matches("none"));

        let conditional_input = Widget::Input {
            id: "password".into(),
            label: Some("Password".into()),
            value: String::new(),
            placeholder: "Enter password".into(),
            secret: true,
            action_id: None,
            visible_when: Some(auth_basic.clone()),
        };
        assert_eq!(conditional_input.visible_when(), Some(&auth_basic));
        assert_eq!(Widget::Divider.visible_when(), None);

        let modal = PluginModal {
            id: "demo".into(),
            title: "Demo".into(),
            subtitle: None,
            widgets: vec![
                conditional_input,
                Widget::Label {
                    text: "Stored in OS keychain".into(),
                    muted: true,
                    mono: false,
                    color: None,
                    size: None,
                    bold: false,
                    visible_when: Some(auth_any),
                },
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
                    visible_when: None,
                },
                Widget::Card {
                    title: Some("Stats".into()),
                    children: vec![Widget::Column {
                        children: vec![Widget::Divider],
                        gap: Some(4.0),
                        visible_when: None,
                    }],
                    bg: Some(Color::Dark),
                    border: None,
                    accent: true,
                    visible_when: None,
                },
            ],
            submit_label: Some("Save".into()),
            cancel_label: Some("Cancel".into()),
            secondary_actions: vec![ModalAction {
                id: "test".into(),
                label: "Test Connection".into(),
            }],
            status: Some(ModalStatus {
                text: "Connected · 12 items".into(),
                color: Some(Color::Hex("#34D399".into())),
            }),
            timer: None,
            width: Some(640.0),
            max_height: Some(600.0),
            hide_footer: false,
        };
        let modal_roundtrip: PluginModal =
            serde_json::from_str(&serde_json::to_string(&modal).unwrap()).unwrap();
        assert_eq!(modal_roundtrip, modal);

        let section: SidebarSection =
            serde_json::from_str(r#"{"heading":"Info","collapsible":true,"collapsed":true}"#)
                .unwrap();
        assert!(section.collapsible && section.collapsed);

        // Strict deny_unknown_fields on widgets, FieldCondition, ModalAction, ModalStatus, and RemoteResource.
        assert!(
            serde_json::from_str::<Widget>(
                r#"{"kind":"list_item","id":"ep3","title":"Ep 3","action_id":"play","thumbnail":{"url":"https://cdn.example.com/a.jpg","origin_grant":null,"extra":1}}"#,
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<FieldCondition>(
                r#"{"field":"auth","equals_any":["basic"],"extra":1}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<ModalAction>(r#"{"id":"test","label":"Test","extra":1}"#)
                .is_err()
        );
        assert!(serde_json::from_str::<ModalStatus>(r#"{"text":"ok","extra":1}"#).is_err());
    }

    #[test]
    fn theme_fonts_direction_and_reserved_prefix_are_strictly_validated() {
        use super::LayoutDirection;

        let spec: UiThemeSpec = serde_json::from_str(
            r#"{
                "name": "RTL Brand",
                "mode": "dark",
                "direction": "rtl",
                "fonts": {
                    "ui": "assets/fonts/brand.ttf",
                    "mono": "assets/fonts/code.otf"
                }
            }"#,
        )
        .unwrap();
        assert_eq!(spec.direction, Some(LayoutDirection::Rtl));
        assert_eq!(spec.fonts.len(), 2);
        assert!(spec.validate().is_ok());

        // Legacy theme JSON omitting `fonts` and `direction` still decodes cleanly.
        let legacy: UiThemeSpec = serde_json::from_str(r#"{"name":"Legacy"}"#).unwrap();
        assert!(legacy.fonts.is_empty());
        assert_eq!(legacy.direction, None);
        assert!(legacy.validate().is_ok());

        // Reserved scoped font prefix in string `ui_font` / `mono_font` is rejected.
        let mut spoof = UiThemeSpec {
            ui_font: Some("irf-u-0123456789abcdef012345".into()),
            ..Default::default()
        };
        assert!(spoof.validate().is_err());
        spoof.ui_font = None;
        spoof.mono_font = Some("IRF-m-0123456789abcdef012345".into());
        assert!(spoof.validate().is_err());

        // Invalid font slot or unsafe font asset path is rejected.
        let mut bad_slot = UiThemeSpec::default();
        bad_slot
            .fonts
            .insert("display".into(), "assets/a.ttf".into());
        assert!(bad_slot.validate().is_err());

        let mut bad_ext = UiThemeSpec::default();
        bad_ext.fonts.insert("ui".into(), "assets/a.woff2".into());
        assert!(bad_ext.validate().is_err());

        let mut traversal = UiThemeSpec::default();
        traversal
            .fonts
            .insert("ui".into(), "assets/../evil.ttf".into());
        assert!(traversal.validate().is_err());

        // Bidi controls remain strictly rejected even when `direction` is `rtl`.
        let rtl_bidi = UiThemeSpec {
            name: Some("RTL\u{202E}Spoof".into()),
            direction: Some(LayoutDirection::Rtl),
            ..Default::default()
        };
        assert!(rtl_bidi.validate().is_err());

        // Locale-based RTL inference.
        assert_eq!(LayoutDirection::from_locale_tag("ar"), LayoutDirection::Rtl);
        assert_eq!(
            LayoutDirection::from_locale_tag("ar-SA"),
            LayoutDirection::Rtl
        );
        assert_eq!(
            LayoutDirection::from_locale_tag("he-IL"),
            LayoutDirection::Rtl
        );
        assert_eq!(
            LayoutDirection::from_locale_tag("fa-IR"),
            LayoutDirection::Rtl
        );
        assert_eq!(
            LayoutDirection::from_locale_tag("ug-Arab"),
            LayoutDirection::Rtl
        );
        assert_eq!(
            LayoutDirection::from_locale_tag("ug-Latn"),
            LayoutDirection::Ltr
        );
        assert_eq!(
            LayoutDirection::from_locale_tag("zh-Hans"),
            LayoutDirection::Ltr
        );
        assert_eq!(LayoutDirection::from_locale_tag("en"), LayoutDirection::Ltr);
    }
}
