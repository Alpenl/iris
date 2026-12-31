//! Validated subtitle language and styling preferences pushed to libmpv via
//! property APIs (never concatenated into command strings).

pub const MAX_SUBTITLE_FONT_CHARS: usize = 80;
pub const MAX_SUBTITLE_BORDER_SIZE: f64 = 10.0;
pub const MAX_SUBTITLE_SHADOW_OFFSET: f64 = 10.0;
pub const DEFAULT_SUBTITLE_BORDER_SIZE: f64 = 3.0;
pub const DEFAULT_SUBTITLE_SHADOW_OFFSET: f64 = 0.0;
pub const DEFAULT_SUBTITLE_BG_OPACITY: u8 = 0;
pub const DEFAULT_SECONDARY_SUB_POS: u16 = 0;
pub const MAX_SECONDARY_SUB_POS: u16 = 150;

/// Clamps secondary subtitle vertical position (`0..=150%`) for mpv `secondary-sub-pos`.
pub const fn secondary_sub_pos_value(pos: u16) -> f64 {
    let clamped = if pos > MAX_SECONDARY_SUB_POS {
        MAX_SECONDARY_SUB_POS
    } else {
        pos
    };
    clamped as f64
}

/// Preferred embedded subtitle language list mapped to mpv `slang`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubtitleLang {
    #[default]
    Auto,
    ZhHans,
    ZhHant,
    En,
}

impl SubtitleLang {
    /// Parses `"auto" | "zh-Hans" | "zh-Hant" | "en"`.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "auto" => Some(Self::Auto),
            "zh-Hans" => Some(Self::ZhHans),
            "zh-Hant" => Some(Self::ZhHant),
            "en" => Some(Self::En),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::ZhHans => "zh-Hans",
            Self::ZhHant => "zh-Hant",
            Self::En => "en",
        }
    }

    pub const fn mpv_slang(self) -> &'static str {
        match self {
            Self::Auto => "",
            Self::ZhHans => "zh-Hans,zh-CN,chs,sc,zh,chi,zho,zh-Hant,zh-TW,cht,tc,en,eng",
            Self::ZhHant => "zh-Hant,zh-TW,cht,tc,zh,chi,zho,zh-Hans,zh-CN,chs,sc,en,eng",
            Self::En => "en,eng,zh-Hans,zh-CN,chs,sc,zh,chi,zho",
        }
    }
}

/// Controls how mpv applies custom subtitle styling over ASS/SSA subtitles (`sub-ass-override`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubtitleAssOverride {
    No,
    #[default]
    Scale,
    Force,
    Strip,
}

impl SubtitleAssOverride {
    /// Parses `"no" | "scale" | "force" | "strip"`.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "no" => Some(Self::No),
            "scale" => Some(Self::Scale),
            "force" => Some(Self::Force),
            "strip" => Some(Self::Strip),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::No => "no",
            Self::Scale => "scale",
            Self::Force => "force",
            Self::Strip => "strip",
        }
    }
}

/// Validation failure returned when subtitle preferences contain unsafe or out-of-range values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubtitleStyleError {
    InvalidFont,
    InvalidBorderSize,
    InvalidShadowOffset,
    InvalidBackgroundOpacity,
}

/// Typed subtitle language and styling preferences for embedded libmpv subtitles.
#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleStyle {
    pub lang: SubtitleLang,
    pub font: String,
    pub border_size: f64,
    pub shadow_offset: f64,
    pub background_opacity: u8,
    pub ass_override: SubtitleAssOverride,
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self {
            lang: SubtitleLang::Auto,
            font: String::new(),
            border_size: DEFAULT_SUBTITLE_BORDER_SIZE,
            shadow_offset: DEFAULT_SUBTITLE_SHADOW_OFFSET,
            background_opacity: DEFAULT_SUBTITLE_BG_OPACITY,
            ass_override: SubtitleAssOverride::Scale,
        }
    }
}

/// Maps subtitle box opacity (`0..=100`) to mpv's `#AARRGGBB` black tint.
pub fn subtitle_back_color_hex(opacity_percent: u8) -> String {
    let clamped = opacity_percent.min(100);
    let alpha = ((u16::from(clamped) * 255 + 50) / 100) as u8;
    format!("#{alpha:02X}000000")
}

/// Validates a subtitle font family name. Rejects control characters, newlines, NUL,
/// Unicode bidi controls, and names longer than [`MAX_SUBTITLE_FONT_CHARS`].
/// An empty (or whitespace-only) name resets mpv to its default `"sans-serif"`.
pub fn validate_subtitle_font(raw: &str) -> Result<String, SubtitleStyleError> {
    if iris_base::text::has_control_or_bidi(raw) {
        return Err(SubtitleStyleError::InvalidFont);
    }
    let trimmed = raw.trim();
    if trimmed.chars().count() > MAX_SUBTITLE_FONT_CHARS {
        return Err(SubtitleStyleError::InvalidFont);
    }
    Ok(trimmed.to_owned())
}

#[derive(Debug, PartialEq)]
enum PropertyValue<'a> {
    Str(&'a str),
    OwnedStr(String),
    F64(f64),
}

impl SubtitleStyle {
    /// Returns a validated, whitespace-trimmed copy ready to apply to libmpv.
    pub fn validate(&self) -> Result<Self, SubtitleStyleError> {
        let font = validate_subtitle_font(&self.font)?;
        if !self.border_size.is_finite()
            || !(0.0..=MAX_SUBTITLE_BORDER_SIZE).contains(&self.border_size)
        {
            return Err(SubtitleStyleError::InvalidBorderSize);
        }
        if !self.shadow_offset.is_finite()
            || !(0.0..=MAX_SUBTITLE_SHADOW_OFFSET).contains(&self.shadow_offset)
        {
            return Err(SubtitleStyleError::InvalidShadowOffset);
        }
        if self.background_opacity > 100 {
            return Err(SubtitleStyleError::InvalidBackgroundOpacity);
        }
        Ok(Self {
            lang: self.lang,
            font,
            border_size: self.border_size,
            shadow_offset: self.shadow_offset,
            background_opacity: self.background_opacity,
            ass_override: self.ass_override,
        })
    }

    pub fn back_color_hex(&self) -> String {
        subtitle_back_color_hex(self.background_opacity)
    }

    fn mpv_properties(&self) -> [(&'static str, PropertyValue<'_>); 6] {
        let font = if self.font.is_empty() {
            "sans-serif"
        } else {
            self.font.as_str()
        };
        [
            ("slang", PropertyValue::Str(self.lang.mpv_slang())),
            ("sub-font", PropertyValue::Str(font)),
            ("sub-border-size", PropertyValue::F64(self.border_size)),
            ("sub-shadow-offset", PropertyValue::F64(self.shadow_offset)),
            (
                "sub-back-color",
                PropertyValue::OwnedStr(self.back_color_hex()),
            ),
            (
                "sub-ass-override",
                PropertyValue::Str(self.ass_override.as_str()),
            ),
        ]
    }

    pub(in crate::worker) fn apply_async(&self, client: &iris_mpv::Mpv) {
        for (name, value) in self.mpv_properties() {
            // Optional subtitle styling must never abort playback on older libmpv builds.
            let _ = match value {
                PropertyValue::Str(s) => client.set_property_string_async(name, s),
                PropertyValue::OwnedStr(ref s) => client.set_property_string_async(name, s),
                PropertyValue::F64(v) => client.set_property_f64_async(name, v),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitle_enums_parse_strictly() {
        for lang in [
            SubtitleLang::Auto,
            SubtitleLang::ZhHans,
            SubtitleLang::ZhHant,
            SubtitleLang::En,
        ] {
            assert_eq!(SubtitleLang::parse(lang.as_str()), Some(lang));
        }
        assert_eq!(SubtitleLang::parse("zh-hans"), None);
        assert_eq!(SubtitleLang::Auto.mpv_slang(), "");

        for mode in [
            SubtitleAssOverride::No,
            SubtitleAssOverride::Scale,
            SubtitleAssOverride::Force,
            SubtitleAssOverride::Strip,
        ] {
            assert_eq!(SubtitleAssOverride::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(SubtitleAssOverride::parse("invalid"), None);
    }

    #[test]
    fn back_color_hex_maps_opacity_deterministically() {
        assert_eq!(subtitle_back_color_hex(0), "#00000000");
        assert_eq!(subtitle_back_color_hex(50), "#80000000");
        assert_eq!(subtitle_back_color_hex(100), "#FF000000");
        assert_eq!(subtitle_back_color_hex(200), "#FF000000");
    }

    #[test]
    fn secondary_sub_pos_clamps_to_mpv_bounds() {
        assert_eq!(secondary_sub_pos_value(0), 0.0);
        assert_eq!(secondary_sub_pos_value(25), 25.0);
        assert_eq!(secondary_sub_pos_value(150), 150.0);
        assert_eq!(secondary_sub_pos_value(250), 150.0);
    }

    #[test]
    fn validate_rejects_unsafe_fonts_and_out_of_range_numbers() {
        let base = SubtitleStyle::default();
        assert_eq!(base.validate(), Ok(base.clone()));

        for bad_font in [
            "Noto\nSans",
            "Noto\rSans",
            "Noto\0Sans",
            "Noto\tSans",
            "\u{2066}Noto",
            "\u{202E}Noto",
            &"A".repeat(MAX_SUBTITLE_FONT_CHARS + 1),
        ] {
            let style = SubtitleStyle {
                font: bad_font.to_owned(),
                ..base.clone()
            };
            assert_eq!(style.validate(), Err(SubtitleStyleError::InvalidFont));
        }

        let trimmed = SubtitleStyle {
            font: "  Noto Sans SC  ".to_owned(),
            ..base.clone()
        }
        .validate()
        .unwrap();
        assert_eq!(trimmed.font, "Noto Sans SC");

        let unicode_ok = SubtitleStyle {
            font: "思".repeat(MAX_SUBTITLE_FONT_CHARS),
            ..base.clone()
        };
        assert!(unicode_ok.validate().is_ok());

        for bad_border in [-0.1, 10.1, f64::NAN, f64::INFINITY] {
            let style = SubtitleStyle {
                border_size: bad_border,
                ..base.clone()
            };
            assert_eq!(style.validate(), Err(SubtitleStyleError::InvalidBorderSize));
        }
        for bad_shadow in [-1.0, 10.5, f64::NAN, f64::NEG_INFINITY] {
            let style = SubtitleStyle {
                shadow_offset: bad_shadow,
                ..base.clone()
            };
            assert_eq!(
                style.validate(),
                Err(SubtitleStyleError::InvalidShadowOffset)
            );
        }
        assert_eq!(
            SubtitleStyle {
                background_opacity: 101,
                ..base
            }
            .validate(),
            Err(SubtitleStyleError::InvalidBackgroundOpacity)
        );
    }

    #[test]
    fn mpv_properties_map_all_six_options_with_default_font_reset() {
        let default = SubtitleStyle::default();
        assert_eq!(
            default.mpv_properties(),
            [
                ("slang", PropertyValue::Str("")),
                ("sub-font", PropertyValue::Str("sans-serif")),
                ("sub-border-size", PropertyValue::F64(3.0)),
                ("sub-shadow-offset", PropertyValue::F64(0.0)),
                (
                    "sub-back-color",
                    PropertyValue::OwnedStr("#00000000".into())
                ),
                ("sub-ass-override", PropertyValue::Str("scale")),
            ]
        );

        let custom = SubtitleStyle {
            lang: SubtitleLang::ZhHant,
            font: "PingFang TC".into(),
            border_size: 4.5,
            shadow_offset: 2.0,
            background_opacity: 100,
            ass_override: SubtitleAssOverride::Force,
        }
        .validate()
        .unwrap();
        assert_eq!(
            custom.mpv_properties(),
            [
                (
                    "slang",
                    PropertyValue::Str(SubtitleLang::ZhHant.mpv_slang())
                ),
                ("sub-font", PropertyValue::Str("PingFang TC")),
                ("sub-border-size", PropertyValue::F64(4.5)),
                ("sub-shadow-offset", PropertyValue::F64(2.0)),
                (
                    "sub-back-color",
                    PropertyValue::OwnedStr("#FF000000".into())
                ),
                ("sub-ass-override", PropertyValue::Str("force")),
            ]
        );
    }
}
