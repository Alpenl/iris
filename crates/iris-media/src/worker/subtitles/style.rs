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
    (if pos > MAX_SECONDARY_SUB_POS {
        MAX_SECONDARY_SUB_POS
    } else {
        pos
    }) as f64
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
    let alpha = ((u16::from(opacity_percent.min(100)) * 255 + 50) / 100) as u8;
    format!("#{alpha:02X}000000")
}

/// Validates a subtitle font family name. Rejects control characters, newlines, NUL,
/// Unicode bidi controls, and names longer than [`MAX_SUBTITLE_FONT_CHARS`].
pub fn validate_subtitle_font(raw: &str) -> Result<String, SubtitleStyleError> {
    if iris_base::text::has_control_or_bidi(raw) {
        return Err(SubtitleStyleError::InvalidFont);
    }
    let trimmed = raw.trim();
    (trimmed.chars().count() <= MAX_SUBTITLE_FONT_CHARS)
        .then(|| trimmed.to_owned())
        .ok_or(SubtitleStyleError::InvalidFont)
}

impl SubtitleStyle {
    /// Returns a validated, whitespace-trimmed copy ready to apply to libmpv.
    pub fn validate(&self) -> Result<Self, SubtitleStyleError> {
        let font = validate_subtitle_font(&self.font)?;
        let valid_range = |v: f64, max: f64| v.is_finite() && (0.0..=max).contains(&v);
        if !valid_range(self.border_size, MAX_SUBTITLE_BORDER_SIZE) {
            return Err(SubtitleStyleError::InvalidBorderSize);
        }
        if !valid_range(self.shadow_offset, MAX_SUBTITLE_SHADOW_OFFSET) {
            return Err(SubtitleStyleError::InvalidShadowOffset);
        }
        if self.background_opacity > 100 {
            return Err(SubtitleStyleError::InvalidBackgroundOpacity);
        }
        Ok(Self { font, ..*self })
    }

    pub fn back_color_hex(&self) -> String {
        subtitle_back_color_hex(self.background_opacity)
    }

    fn resolved_font(&self) -> &str {
        if self.font.is_empty() {
            "sans-serif"
        } else {
            &self.font
        }
    }

    pub(in crate::worker) fn apply_async(&self, client: &iris_mpv::Mpv) {
        // Optional subtitle styling must never abort playback on older libmpv builds.
        let back = self.back_color_hex();
        for (name, val) in [
            ("slang", self.lang.mpv_slang()),
            ("sub-font", self.resolved_font()),
            ("sub-back-color", back.as_str()),
            ("sub-ass-override", self.ass_override.as_str()),
        ] {
            let _ = client.set_property_string_async(name, val);
        }
        for (name, val) in [
            ("sub-border-size", self.border_size),
            ("sub-shadow-offset", self.shadow_offset),
        ] {
            let _ = client.set_property_f64_async(name, val);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitle_enums_and_helpers_map_strictly() {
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
        assert_eq!(subtitle_back_color_hex(0), "#00000000");
        assert_eq!(subtitle_back_color_hex(50), "#80000000");
        assert_eq!(subtitle_back_color_hex(100), "#FF000000");
        assert_eq!(subtitle_back_color_hex(200), "#FF000000");
        assert_eq!(secondary_sub_pos_value(0), 0.0);
        assert_eq!(secondary_sub_pos_value(25), 25.0);
        assert_eq!(secondary_sub_pos_value(150), 150.0);
        assert_eq!(secondary_sub_pos_value(250), 150.0);
    }

    #[test]
    fn validate_rejects_unsafe_fonts_and_out_of_range_numbers() {
        let base = SubtitleStyle::default();
        assert_eq!(base.validate(), Ok(base.clone()));
        assert_eq!(base.resolved_font(), "sans-serif");

        for bad_font in [
            "Noto\nSans",
            "Noto\rSans",
            "Noto\0Sans",
            "Noto\tSans",
            "\u{2066}Noto",
            "\u{202E}Noto",
            &"A".repeat(MAX_SUBTITLE_FONT_CHARS + 1),
        ] {
            assert_eq!(
                SubtitleStyle {
                    font: bad_font.into(),
                    ..base.clone()
                }
                .validate(),
                Err(SubtitleStyleError::InvalidFont)
            );
        }

        let trimmed = SubtitleStyle {
            font: "  Noto Sans SC  ".into(),
            ..base.clone()
        }
        .validate()
        .unwrap();
        assert_eq!(trimmed.resolved_font(), "Noto Sans SC");
        assert!(
            SubtitleStyle {
                font: "思".repeat(MAX_SUBTITLE_FONT_CHARS),
                ..base.clone()
            }
            .validate()
            .is_ok()
        );

        for bad in [-0.1, 10.1, f64::NAN, f64::INFINITY] {
            assert_eq!(
                SubtitleStyle {
                    border_size: bad,
                    ..base.clone()
                }
                .validate(),
                Err(SubtitleStyleError::InvalidBorderSize)
            );
            assert_eq!(
                SubtitleStyle {
                    shadow_offset: bad,
                    ..base.clone()
                }
                .validate(),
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
}
