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

    pub fn display_description(self, english: bool) -> &'static str {
        if english { self.desc_en } else { self.desc_zh }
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
    title: f32,
}

impl Metrics {
    /// A 36px row must fit inside an unscaled 32px system title bar.
    pub fn icon_hit(self) -> f32 {
        self.row.min(self.title_height(32.)).min(32.)
    }

    pub fn title_height(self, native: f32) -> f32 {
        if native >= 36. { self.dock } else { self.title }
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
        dock: 36.,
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
        dock: 36.,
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
        dock: 40.,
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
        dock: 44.,
        ui_scale: UiSize::XLarge.layout_scale(),
        title: 40.,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Theme,
    Size,
    Language,
    Font,
    Mono,
    TimelineCurve,
    Reset,
}

impl Change {
    pub const ALL: [Self; 7] = [
        Self::Theme,
        Self::Size,
        Self::Language,
        Self::Font,
        Self::Mono,
        Self::TimelineCurve,
        Self::Reset,
    ];
    pub fn id(self) -> &'static str {
        match self {
            Self::Theme => "theme",
            Self::Size => "size",
            Self::Language => "language",
            Self::Font => "ui-font",
            Self::Mono => "mono-font",
            Self::TimelineCurve => "timeline-style",
            Self::Reset => "reset",
        }
    }
    pub fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Theme => ("主题", "Theme"),
            Self::Size => ("界面大小", "Interface size"),
            Self::Language => ("语言", "Language"),
            Self::Font => ("界面字体", "Interface font"),
            Self::Mono => ("等宽字体", "Monospace font"),
            Self::TimelineCurve => ("时间轴样式", "Timeline style"),
            Self::Reset => ("恢复默认外观", "Reset appearance"),
        }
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
    pub fn timeline_curve(self) -> bool {
        self.timeline_curve
    }
    pub fn english(self) -> bool {
        self.english
    }
    pub fn label<'a>(self, zh: &'a str, en: &'a str) -> &'a str {
        if self.english { en } else { zh }
    }
    pub fn title(self, change: Change) -> &'static str {
        let (zh, en) = change.names();
        self.label(zh, en)
    }
    pub fn value(self, change: Change) -> &'static str {
        match change {
            Change::Theme => self.label(THEMES[self.theme].zh, THEMES[self.theme].en),
            Change::Size => self.label(
                ["小", "标准", "大", "特大"][self.size],
                ["Small", "Standard", "Large", "Extra large"][self.size],
            ),
            Change::Language => self.label("简体中文", "English"),
            Change::Font if self.system_ui => self.label("系统字体", "System font"),
            Change::Font => self.font(),
            Change::Mono => self.mono(),
            Change::TimelineCurve if self.timeline_curve() => {
                self.label("高能（无数据时显示标准）", "Energy (standard without data)")
            }
            Change::TimelineCurve => self.label("标准", "Standard"),
            Change::Reset => "",
        }
    }
    pub fn supports(self, change: Change) -> bool {
        change != Change::Mono || self.alternate_mono.is_some()
    }
    /// A shortcut stops at either endpoint. The settings row cycles.
    pub fn scale(&mut self, direction: i8) {
        self.size = match direction.cmp(&0) {
            std::cmp::Ordering::Less => self.size.saturating_sub(1),
            std::cmp::Ordering::Equal => 1,
            std::cmp::Ordering::Greater => (self.size + 1).min(SIZES.len() - 1),
        };
    }
    pub fn apply(&mut self, change: Change) -> bool {
        if !self.supports(change) {
            return false;
        }
        match change {
            Change::Theme => {
                self.theme = (self.theme + 1) % THEMES.len();
                *self = self.with_palette(THEMES[self.theme].colors);
            }
            Change::Size => self.size = (self.size + 1) % SIZES.len(),
            Change::Language => self.english = !self.english,
            Change::Font => self.system_ui = !self.system_ui,
            Change::Mono => self.use_alternate = !self.use_alternate,
            Change::TimelineCurve => self.timeline_curve = !self.timeline_curve,
            Change::Reset => *self = Self::new(self.alternate_mono),
        }
        true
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
