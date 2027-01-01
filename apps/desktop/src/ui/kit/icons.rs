//! Centralized embedded 16×16 monochrome SVG icons from `Resources/Icons/*.svg`.
//!
//! GPUI renders these SVGs from static byte slices tinted via `.text_color(...)`,
//! with zero runtime filesystem I/O and identical coverage across the desktop app
//! and the isolated `ui_gallery` example.
#![allow(dead_code)]

use gpui::{Pixels, Rgba, Styled, Svg, svg};

use super::tokens::ThemeTokens;

macro_rules! define_glyphs {
    ($($variant:ident => $file:literal),* $(,)?) => {
        /// Every monochrome 16×16 UI glyph bundled under `Resources/Icons/`.
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        #[repr(u8)]
        pub enum Glyph {
            $($variant),*
        }

        impl Glyph {
            /// All bundled glyphs in canonical declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            /// Canonical kebab-case stem matching `Resources/Icons/<name>.svg`.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $file),*
                }
            }

            /// Embedded UTF-8 SVG bytes for GPUI's `svg().data(...)`.
            pub const fn bytes(self) -> &'static [u8] {
                match self {
                    $(Self::$variant => include_bytes!(concat!(
                        "../../../../../Resources/Icons/",
                        $file,
                        ".svg"
                    ))),*
                }
            }

            /// Resolves a glyph by canonical name (case-insensitive, plus `star_fill` alias).
            pub fn from_name(name: &str) -> Option<Self> {
                let normalized = name.trim();
                let bytes = normalized.as_bytes();
                if bytes.is_empty() || bytes.len() > 24 {
                    return None;
                }
                if !bytes.iter().any(u8::is_ascii_uppercase) {
                    return match normalized {
                        $($file => Some(Self::$variant),)*
                        "star_fill" => Some(Self::StarFill),
                        _ => None,
                    };
                }
                let mut lower = [0u8; 24];
                for (dst, &src) in lower.iter_mut().zip(bytes.iter()) {
                    *dst = src.to_ascii_lowercase();
                }
                let lower_str = std::str::from_utf8(&lower[..bytes.len()]).ok()?;
                match lower_str {
                    $($file => Some(Self::$variant),)*
                    "star_fill" => Some(Self::StarFill),
                    _ => None,
                }
            }
        }
    };
}

define_glyphs! {
    AlignCenter => "align-center",
    AlignLeft => "align-left",
    AlignRight => "align-right",
    ArrowUp => "arrow-up",
    Aspect => "aspect",
    Audio => "audio",
    Bookmark => "bookmark",
    Camera => "camera",
    Check => "check",
    ChevronsDown => "chevrons-down",
    ChevronsLeft => "chevrons-left",
    ChevronsRight => "chevrons-right",
    Close => "close",
    Command => "command",
    CopyImage => "copy-image",
    Crop => "crop",
    DeleteImage => "delete-image",
    Expand => "expand",
    FilePath => "file-path",
    Filmstrip => "filmstrip",
    Fit => "fit",
    FlipH => "flip-h",
    Folder => "folder",
    FolderOpen => "folder-open",
    Frameless => "frameless",
    Fullscreen => "fullscreen",
    FullscreenExit => "fullscreen-exit",
    Globe => "globe",
    Info => "info",
    Layers => "layers",
    Link => "link",
    Maximize => "maximize",
    Menu => "menu",
    Minimize => "minimize",
    Minus => "minus",
    More => "more",
    Music => "music",
    Next => "next",
    Notes => "notes",
    PanelLeft => "panel-left",
    PanelRight => "panel-right",
    Pause => "pause",
    Photo => "photo",
    Pin => "pin",
    PinFill => "pin-fill",
    Play => "play",
    PlayNext => "play-next",
    Plus => "plus",
    Prev => "prev",
    Preview => "preview",
    Puzzle => "puzzle",
    Refresh => "refresh",
    Repeat => "repeat",
    RepeatOne => "repeat-one",
    Restore => "restore",
    Rotate => "rotate",
    Search => "search",
    Settings => "settings",
    Shuffle => "shuffle",
    Sliders => "sliders",
    Sort => "sort",
    Star => "star",
    StarFill => "star-fill",
    Subtitles => "subtitles",
    Video => "video",
    Volume => "volume",
    VolumeMute => "volume-mute",
}

/// Semantic icon size steps derived from [`ThemeTokens`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconSize {
    Sm,
    Md,
    Lg,
}

impl IconSize {
    #[inline]
    pub const fn pixels(self, t: ThemeTokens) -> Pixels {
        match self {
            Self::Sm => t.icon_sm,
            Self::Md => t.icon_md,
            Self::Lg => t.icon_lg,
        }
    }
}

/// Purely visual icon selection from a filename. Never filters, rejects, or routes entries.
pub fn file_glyph(name: &str) -> Glyph {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return Glyph::AlignLeft;
    };
    if ["mp4", "mkv", "webm", "mov", "avi", "ts", "m3u8"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
    {
        Glyph::Video
    } else if ["wav", "m4a", "mp3", "flac", "aac", "ogg", "opus"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
    {
        Glyph::Music
    } else if ["jpg", "jpeg", "png", "webp", "gif", "avif", "heic", "dng"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
    {
        Glyph::Photo
    } else if ["zip", "cbz"].iter().any(|e| ext.eq_ignore_ascii_case(e)) {
        Glyph::Layers
    } else {
        Glyph::AlignLeft
    }
}

/// Renders raw embedded SVG bytes at an explicit pixel size and color.
#[inline]
pub fn render_bytes(bytes: &'static [u8], size: Pixels, color: Rgba) -> Svg {
    svg().data(bytes).size(size).flex_none().text_color(color)
}

/// Renders a bundled [`Glyph`] at an explicit pixel size and color.
#[inline]
pub fn render_px(glyph: Glyph, size: Pixels, color: Rgba) -> Svg {
    render_bytes(glyph.bytes(), size, color)
}

/// Renders a bundled [`Glyph`] at a semantic [`IconSize`] and explicit color.
#[inline]
pub fn render(glyph: Glyph, size: IconSize, color: Rgba, t: ThemeTokens) -> Svg {
    render_px(glyph, size.pixels(t), color)
}

/// Renders a bundled [`Glyph`] tinted with the primary foreground ink (`t.text`).
#[inline]
pub fn primary(glyph: Glyph, size: IconSize, t: ThemeTokens) -> Svg {
    render(glyph, size, t.text, t)
}

/// Renders a bundled [`Glyph`] tinted with the resting chrome ink (`t.text_dim`).
#[inline]
pub fn muted(glyph: Glyph, size: IconSize, t: ThemeTokens) -> Svg {
    render(glyph, size, t.text_dim, t)
}

/// Renders a bundled [`Glyph`] tinted with the theme accent ink (`t.accent`).
#[inline]
pub fn accent(glyph: Glyph, size: IconSize, t: ThemeTokens) -> Svg {
    render(glyph, size, t.accent, t)
}
