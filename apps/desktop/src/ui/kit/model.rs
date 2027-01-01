//! Window-local preferences, in logical pixels. Shared by the shell, settings
//! and gallery. No persistence or GUI toolkit dependencies here.
#![allow(dead_code)]

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    pub window: u32,
    pub panel: u32,
    pub hover: u32,
    pub selected: u32,
    pub line: u32,
    pub text: u32,
    pub muted: u32,
    pub dim: u32,
    pub faint: u32,
    pub accent: u32,
    pub track: u32,
    /// All tokens are RGB except the translucent dialog backdrop.
    pub scrim: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ThemeExtras {
    /// RGB (24-bit) elevated card/popover surface.
    pub surface_raised: u32,
    /// RGB (24-bit) emphasized 1px border.
    pub line_strong: u32,
    /// RGB (24-bit) semantic danger/error color.
    pub danger: u32,
    /// RGBA (32-bit packed `0xRRGGBBAA`) translucent floating overlay/dock background.
    pub overlay: u32,
    /// RGB (24-bit) timeline buffered segment color.
    pub track_buffer: u32,
    /// RGB (24-bit) titlebar resting surface.
    pub titlebar_bg: u32,
    /// RGB (24-bit) docked control bar surface.
    pub dock_bg: u32,
    /// RGB (24-bit) sidebar panel surface.
    pub sidebar_bg: u32,
    /// RGB (24-bit) inset card surface.
    pub card_bg: u32,
}

struct Theme {
    id: &'static str,
    zh: &'static str,
    en: &'static str,
    desc_zh: &'static str,
    desc_en: &'static str,
    colors: Colors,
    extras: ThemeExtras,
}

#[path = "themes.rs"]
mod themes;
use themes::THEMES;

/// Metadata for a built-in theme, used by pickers, swatches, and the command palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinThemeInfo {
    pub id: &'static str,
    pub zh: &'static str,
    pub en: &'static str,
    pub desc_zh: &'static str,
    pub desc_en: &'static str,
    pub window: u32,
    pub accent: u32,
}

impl BuiltinThemeInfo {
    pub fn display_name(self, english: bool) -> &'static str {
        if english { self.en } else { self.zh }
    }
}

/// Returns metadata for all six built-in themes in canonical display order.
pub fn builtin_themes() -> [BuiltinThemeInfo; 6] {
    std::array::from_fn(|i| {
        let t = &THEMES[i];
        BuiltinThemeInfo {
            id: t.id,
            zh: t.zh,
            en: t.en,
            desc_zh: t.desc_zh,
            desc_en: t.desc_en,
            window: t.colors.window,
            accent: t.colors.accent,
        }
    })
}

/// Resolves a theme ID (case-insensitively) to its canonical built-in ID.
pub fn builtin_theme_id(id: &str) -> Option<&'static str> {
    let key = id.trim();
    THEMES
        .iter()
        .map(|t| t.id)
        .find(|candidate| candidate.eq_ignore_ascii_case(key))
}

fn builtin_theme_index(id: &str) -> Option<usize> {
    let key = id.trim();
    THEMES.iter().position(|t| t.id.eq_ignore_ascii_case(key))
}

/// Four interface density & typography tiers matching main's `UiSize`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UiSize {
    Small = 0,
    #[default]
    Standard = 1,
    Large = 2,
    XLarge = 3,
}

impl UiSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Standard, Self::Large, Self::XLarge];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn from_index(index: usize) -> Self {
        match index {
            0 => Self::Small,
            2 => Self::Large,
            3 => Self::XLarge,
            _ => Self::Standard,
        }
    }

    /// Mainline `UiSize::layout_scale()` (`text_md / 12.0`).
    pub const fn layout_scale(self) -> f32 {
        (match self {
            Self::Small => 12.,
            Self::Standard => 13.,
            Self::Large => 15.,
            Self::XLarge => 17.,
        }) / 12.
    }

    /// Steps one tier down (`Less`), resets to `Standard` (`Equal`), or steps
    /// one tier up (`Greater`), clamping at `Small` and `XLarge`.
    pub fn scaled(self, direction: std::cmp::Ordering) -> Self {
        match direction {
            std::cmp::Ordering::Less => Self::from_index(self.index().saturating_sub(1)),
            std::cmp::Ordering::Equal => Self::Standard,
            std::cmp::Ordering::Greater => {
                Self::from_index((self.index() + 1).min(Self::ALL.len() - 1))
            }
        }
    }

    /// Localized tier name for pickers and badges.
    pub const fn display_name(self, english: bool) -> &'static str {
        match (self, english) {
            (Self::Small, false) => "小",
            (Self::Standard, false) => "标准",
            (Self::Large, false) => "大",
            (Self::XLarge, false) => "特大",
            (Self::Small, true) => "Small",
            (Self::Standard, true) => "Standard",
            (Self::Large, true) => "Large",
            (Self::XLarge, true) => "Extra large",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub text: f32,
    pub small: f32,
    pub text_xs: f32,
    pub text_lg: f32,
    pub icon: f32,
    pub icon_sm: f32,
    pub icon_lg: f32,
    pub control_sm: f32,
    pub control_md: f32,
    pub row: f32,
    pub dock: f32,
    pub ui_scale: f32,
    /// As tall as the native title bar at the standard size.
    pub title: f32,
}

impl Metrics {
    pub fn icon_hit(self) -> f32 {
        self.row.min(self.title).min(32.)
    }
}

const SIZES: [Metrics; 4] = [
    Metrics {
        text: 12.,
        small: 11.,
        text_xs: 10.,
        text_lg: 13.,
        icon: 16.,
        icon_sm: 12.,
        icon_lg: 20.,
        control_sm: 24.,
        control_md: 28.,
        row: 28.,
        dock: 30.,
        ui_scale: UiSize::Small.layout_scale(),
        title: 30.,
    },
    Metrics {
        text: 13.,
        small: 12.,
        text_xs: 11.,
        text_lg: 15.,
        icon: 16.,
        icon_sm: 14.,
        icon_lg: 20.,
        control_sm: 24.,
        control_md: 28.,
        row: 28.,
        dock: 30.,
        ui_scale: UiSize::Standard.layout_scale(),
        title: 32.,
    },
    Metrics {
        text: 15.,
        small: 13.,
        text_xs: 12.,
        text_lg: 17.,
        icon: 18.,
        icon_sm: 16.,
        icon_lg: 22.,
        control_sm: 28.,
        control_md: 32.,
        row: 32.,
        dock: 34.,
        ui_scale: UiSize::Large.layout_scale(),
        title: 36.,
    },
    Metrics {
        text: 17.,
        small: 15.,
        text_xs: 13.,
        text_lg: 20.,
        icon: 20.,
        icon_sm: 18.,
        icon_lg: 24.,
        control_sm: 32.,
        control_md: 36.,
        row: 36.,
        dock: 38.,
        ui_scale: UiSize::XLarge.layout_scale(),
        title: 40.,
    },
];

const MAX_FONT_NAME_CHARS: usize = 80;
const MAX_FONT_NAME_BYTES: usize = u8::MAX as usize;

/// Fixed-capacity validated UTF-8 font family name kept `Copy` with zero heap
/// allocation or memory leaking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FontName {
    bytes: [u8; MAX_FONT_NAME_BYTES],
    len: u8,
}

impl FontName {
    fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_FONT_NAME_BYTES
            || trimmed.chars().count() > MAX_FONT_NAME_CHARS
            || trimmed
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            || trimmed
                .get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("irf-"))
        {
            return None;
        }
        let mut bytes = [0u8; MAX_FONT_NAME_BYTES];
        bytes[..trimmed.len()].copy_from_slice(trimmed.as_bytes());
        Some(Self {
            bytes,
            len: trimmed.len() as u8,
        })
    }

    fn as_str(&self) -> &str {
        // SAFETY: `parse` copies only valid UTF-8 slices with exact byte length.
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Appearance {
    theme: usize,
    colors: Colors,
    size: usize,
    english: bool,
    system_ui: bool,
    timeline_curve: bool,
    alternate_mono: Option<&'static str>,
    use_alternate: bool,
    ui_font_custom: Option<FontName>,
    mono_font_custom: Option<FontName>,
}

impl Default for Appearance {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Appearance {
    pub fn new(alternate_mono: Option<&'static str>) -> Self {
        Self {
            theme: 0,
            colors: THEMES[0].colors,
            size: 1,
            english: false,
            system_ui: false,
            timeline_curve: false,
            alternate_mono,
            use_alternate: false,
            ui_font_custom: None,
            mono_font_custom: None,
        }
    }

    pub fn metrics(self) -> Metrics {
        SIZES[self.size]
    }
    pub fn colors(self) -> Colors {
        self.colors
    }
    /// Derive a surface for one paint pass. Never store a temporary override
    /// as a preference or use it inside a host-controlled confirmation.
    pub fn with_palette(self, colors: Colors) -> Self {
        Self { colors, ..self }
    }
    /// Returns a copy switched to a built-in theme by canonical ID (`"graphite"`,
    /// `"oled"`, `"studio"`, `"glacier"`, `"daylight"`, `"paper"`).
    pub fn with_theme(self, id: &str) -> Option<Self> {
        let index = builtin_theme_index(id)?;
        Some(Self {
            theme: index,
            colors: THEMES[index].colors,
            ..self
        })
    }
    /// Returns a copy switched to the given [`UiSize`] tier.
    pub fn with_size(self, size: UiSize) -> Self {
        Self {
            size: size.index(),
            ..self
        }
    }
    /// Returns a copy switched between Chinese (`false`) and English (`true`).
    pub fn with_english(self, english: bool) -> Self {
        Self { english, ..self }
    }
    /// Returns a copy switched between bundled Space Grotesk (`false`) and system UI font (`true`).
    pub fn with_system_ui(self, system_ui: bool) -> Self {
        Self {
            system_ui,
            ui_font_custom: None,
            ..self
        }
    }
    /// Sets the UI font from a preference string (`None`/`""`/`"iris"`, `"system"`,
    /// or a validated custom family name <= 80 chars without control chars or `irf-`).
    pub fn with_ui_font(self, family: Option<&str>) -> Self {
        let Some(key) = family.map(str::trim).filter(|s| !s.is_empty()) else {
            return self.with_system_ui(false);
        };
        if key.eq_ignore_ascii_case("iris") {
            return self.with_system_ui(false);
        }
        if key.eq_ignore_ascii_case("system") {
            return self.with_system_ui(true);
        }
        Self {
            system_ui: false,
            ui_font_custom: FontName::parse(key),
            ..self
        }
    }
    /// Returns a copy toggling the detected alternate monospace font when available.
    pub fn with_alternate_mono(self, use_alternate: bool) -> Self {
        Self {
            use_alternate: use_alternate && self.alternate_mono.is_some(),
            mono_font_custom: None,
            ..self
        }
    }
    /// Sets the monospace font from a preference string (`None`/`""`/`"iris"`, `"system"`,
    /// or a validated custom family name <= 80 chars without control chars or `irf-`).
    pub fn with_mono_font(self, family: Option<&str>) -> Self {
        let Some(key) = family.map(str::trim).filter(|s| !s.is_empty()) else {
            return self.with_alternate_mono(false);
        };
        if key.eq_ignore_ascii_case("iris") {
            return self.with_alternate_mono(false);
        }
        if key.eq_ignore_ascii_case("system") {
            return self.with_alternate_mono(true);
        }
        Self {
            use_alternate: false,
            mono_font_custom: FontName::parse(key),
            ..self
        }
    }
    /// Returns a copy toggling the energy-curve timeline style.
    pub fn with_timeline_curve(self, timeline_curve: bool) -> Self {
        Self {
            timeline_curve,
            ..self
        }
    }
    /// Returns default appearance while preserving the detected alternate monospace font.
    pub fn reset(self) -> Self {
        Self::new(self.alternate_mono)
    }
    pub fn theme_id(self) -> &'static str {
        THEMES[self.theme].id
    }
    pub fn theme_index(self) -> usize {
        self.theme
    }
    pub fn theme_info(self) -> BuiltinThemeInfo {
        let t = &THEMES[self.theme];
        BuiltinThemeInfo {
            id: t.id,
            zh: t.zh,
            en: t.en,
            desc_zh: t.desc_zh,
            desc_en: t.desc_en,
            window: t.colors.window,
            accent: t.colors.accent,
        }
    }
    pub fn ui_size(self) -> UiSize {
        UiSize::from_index(self.size)
    }
    pub fn size_index(self) -> usize {
        self.size
    }
    pub fn has_custom_palette(self) -> bool {
        self.colors != THEMES[self.theme].colors
    }
    pub(crate) fn theme_extras(self) -> Option<ThemeExtras> {
        (!self.has_custom_palette()).then_some(THEMES[self.theme].extras)
    }
    pub fn font(self) -> &'static str {
        if self.system_ui {
            ".SystemUIFont"
        } else {
            "Space Grotesk"
        }
    }
    pub fn mono(self) -> &'static str {
        if self.use_alternate
            && let Some(family) = self.alternate_mono
        {
            family
        } else {
            "IBM Plex Mono"
        }
    }
    /// Active UI font family including validated custom font names.
    pub fn ui_font_name(&self) -> &str {
        self.ui_font_custom
            .as_ref()
            .map_or(self.font(), FontName::as_str)
    }
    /// The bundled UI face comes in one weight, so heavier text uses the
    /// system family.
    pub fn strong_font_name(&self) -> &str {
        self.ui_font_custom
            .as_ref()
            .map_or(".SystemUIFont", FontName::as_str)
    }
    /// Active monospace font family including validated custom font names.
    pub fn mono_font_name(&self) -> &str {
        self.mono_font_custom
            .as_ref()
            .map_or(self.mono(), FontName::as_str)
    }
    pub fn custom_ui_font(&self) -> Option<&str> {
        self.ui_font_custom.as_ref().map(FontName::as_str)
    }
    pub fn custom_mono_font(&self) -> Option<&str> {
        self.mono_font_custom.as_ref().map(FontName::as_str)
    }
    pub fn system_ui(self) -> bool {
        self.system_ui
    }
    pub fn alternate_mono(self) -> bool {
        self.use_alternate && self.alternate_mono.is_some()
    }
    pub fn has_alternate_mono(self) -> bool {
        self.alternate_mono.is_some()
    }
    pub fn timeline_curve(self) -> bool {
        self.timeline_curve
    }
    pub fn english(self) -> bool {
        self.english
    }
    pub fn label<'a>(self, zh: &'a str, en: &'a str) -> &'a str {
        if self.english { en } else { zh }
    }
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub struct ControlState {
    /// Toggle value only. Keyboard focus and search highlights are visual.
    pub selected: Option<bool>,
    pub disabled: Option<&'static str>,
    pub busy: Option<&'static str>,
}

impl ControlState {
    pub fn enabled(self) -> bool {
        self.reason().is_none()
    }
    pub fn reason(self) -> Option<&'static str> {
        self.busy.or(self.disabled)
    }
}

pub fn compact(width: f32, a: Appearance) -> bool {
    !width.is_finite() || width < 640. * (a.metrics().text / 13.).max(1.)
}

pub fn fraction(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0., 1.)
    } else {
        0.
    }
}

pub struct PanelBounds {
    pub width: f32,
    pub top: f32,
    pub height: f32,
}

pub fn panel_bounds(width: f32, height: f32) -> PanelBounds {
    let positive = |v: f32| if v.is_finite() { v.max(0.) } else { 0. };
    let top = (positive(height) * 0.08).clamp(12., 56.);
    PanelBounds {
        top,
        width: (positive(width) - 24.).clamp(1., 560.),
        height: (positive(height) - top - 12.).clamp(1., 440.),
    }
}
