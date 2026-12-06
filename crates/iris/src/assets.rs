//! Icons compiled into the binary and served to GPUI's `svg()` element.
//!
//! The SVGs in `Resources/Icons` are drawn on a 16x16 grid with square
//! corners; GPUI uses only their alpha, tinted with the element's text colour.
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{LazyLock, PoisonError, RwLock};

use gpui::{AssetSource, SharedString};

const MAX_THEME_ICONS: usize = 128;

#[derive(Default)]
struct ThemeIconPack {
    version: u64,
    icons: BTreeMap<String, Vec<u8>>,
}

static THEME_ICONS: LazyLock<RwLock<ThemeIconPack>> =
    LazyLock::new(|| RwLock::new(ThemeIconPack::default()));

/// Updates the active theme SVG icon override pack (built-in icon overrides and custom named
/// theme SVGs, capped at `MAX_THEME_ICONS = 128`). Returns the monotonic pack version used in
/// `"theme-icons/{version}/{name}.svg"` cache-busting asset paths.
pub(crate) fn set_theme_icon_overrides(overrides: Option<&BTreeMap<String, String>>) -> u64 {
    let mut next = BTreeMap::new();
    if let Some(map) = overrides {
        for (raw_name, svg) in map {
            if next.len() >= MAX_THEME_ICONS {
                break;
            }
            let key = if let Some(icon) = Icon::from_name(raw_name) {
                icon.name().to_string()
            } else {
                let trimmed = raw_name.trim();
                if !iris_api::is_valid_id(trimmed) {
                    continue;
                }
                trimmed.to_ascii_lowercase()
            };
            let trimmed = svg.trim();
            let bytes = trimmed.as_bytes();
            if bytes.len() <= 16 * 1024
                && bytes
                    .get(..4)
                    .is_some_and(|head| head.eq_ignore_ascii_case(b"<svg"))
                && bytes
                    .get(bytes.len().saturating_sub(6)..)
                    .is_some_and(|tail| tail.eq_ignore_ascii_case(b"</svg>"))
            {
                next.insert(key, bytes.to_vec());
            }
        }
    }
    let mut guard = THEME_ICONS.write().unwrap_or_else(PoisonError::into_inner);
    if guard.icons != next {
        guard.version = guard.version.wrapping_add(1);
        guard.icons = next;
    }
    guard.version
}

/// Returns the active GPUI asset path for `icon`, resolving to a versioned
/// `"theme-icons/{version}/{name}.svg"` override when provided by the active theme.
pub(crate) fn icon_path(icon: Icon) -> SharedString {
    let guard = THEME_ICONS.read().unwrap_or_else(PoisonError::into_inner);
    if guard.icons.contains_key(icon.name()) {
        SharedString::from(format!("theme-icons/{}/{}.svg", guard.version, icon.name()))
    } else {
        SharedString::from(icon.path())
    }
}

/// Resolves a host icon name or theme-bundled custom SVG icon name into a GPUI asset path.
pub(crate) fn custom_icon_path(name: &str) -> Option<SharedString> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(builtin) = Icon::from_name(trimmed) {
        return Some(icon_path(builtin));
    }
    let key = trimmed.to_ascii_lowercase();
    let guard = THEME_ICONS.read().unwrap_or_else(PoisonError::into_inner);
    guard
        .icons
        .contains_key(&key)
        .then(|| SharedString::from(format!("theme-icons/{}/{key}.svg", guard.version)))
}

macro_rules! icons {
    ($($variant:ident => $file:literal),* $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub(crate) enum Icon {
            $($variant),*
        }

        impl Icon {
            #[cfg(test)]
            pub(crate) const ALL: &'static [Self] = &[$(Self::$variant),*];

            pub(crate) fn name(self) -> &'static str {
                match self {
                    $(Icon::$variant => $file),*
                }
            }

            pub(crate) fn path(self) -> &'static str {
                match self {
                    $(Icon::$variant => concat!("icons/", $file, ".svg")),*
                }
            }

            pub(crate) fn from_name(name: &str) -> Option<Self> {
                let normalized = name.trim();
                $(
                    if normalized.eq_ignore_ascii_case($file) {
                        return Some(Icon::$variant);
                    }
                )*
                if normalized.eq_ignore_ascii_case("star_fill") {
                    return Some(Icon::StarFill);
                }
                None
            }
        }

        const ICONS: &[(&str, &[u8])] = &[
            $((
                concat!("icons/", $file, ".svg"),
                include_bytes!(concat!("../../../Resources/Icons/", $file, ".svg")),
            )),*
        ];
    };
}

icons! {
    Play => "play",
    Pause => "pause",
    Prev => "prev",
    Next => "next",
    Star => "star",
    StarFill => "star-fill",
    Fullscreen => "fullscreen",
    FullscreenExit => "fullscreen-exit",
    PanelLeft => "panel-left",
    PanelRight => "panel-right",
    Subtitles => "subtitles",
    Audio => "audio",
    Volume => "volume",
    VolumeMute => "volume-mute",
    Video => "video",
    Photo => "photo",
    Fit => "fit",
    Plus => "plus",
    Minus => "minus",
    Settings => "settings",
    FolderOpen => "folder-open",
    Refresh => "refresh",
    Repeat => "repeat",
    Rotate => "rotate",
    Close => "close",
    Minimize => "minimize",
    Maximize => "maximize",
    Restore => "restore",
    Check => "check",
    Pin => "pin",
    Search => "search",
    Sort => "sort",
    Camera => "camera",
    Info => "info",
    More => "more",
    Folder => "folder",
    ArrowUp => "arrow-up",
    Filmstrip => "filmstrip",
    Music => "music",
    FlipH => "flip-h",
    Aspect => "aspect",
    Puzzle => "puzzle",
    Command => "command",
    Globe => "globe",
    Layers => "layers",
    Sliders => "sliders",
    Bookmark => "bookmark",
    Link => "link",
    Menu => "menu",
}

pub(crate) struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        if let Some(rest) = path.strip_prefix("theme-icons/")
            && let Some((_, file_name)) = rest.split_once('/')
            && let Some(name) = file_name.strip_suffix(".svg")
        {
            let guard = THEME_ICONS.read().unwrap_or_else(PoisonError::into_inner);
            if let Some(bytes) = guard.icons.get(name) {
                return Ok(Some(Cow::Owned(bytes.clone())));
            }
        }
        Ok(ICONS
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, _)| SharedString::from(*p))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use gpui::AssetSource;

    use super::{Assets, Icon};

    #[test]
    fn maps_plugin_icon_names_and_loads_embedded_svgs() {
        let expected = [
            ("globe", Icon::Globe),
            ("layers", Icon::Layers),
            ("sliders", Icon::Sliders),
            ("bookmark", Icon::Bookmark),
            ("link", Icon::Link),
            ("puzzle", Icon::Puzzle),
            ("star", Icon::Star),
            ("star-fill", Icon::StarFill),
            ("video", Icon::Video),
            ("photo", Icon::Photo),
            ("music", Icon::Music),
            ("camera", Icon::Camera),
            ("repeat", Icon::Repeat),
            ("aspect", Icon::Aspect),
            ("rotate", Icon::Rotate),
            ("info", Icon::Info),
            ("settings", Icon::Settings),
            ("search", Icon::Search),
            ("folder", Icon::Folder),
            ("pin", Icon::Pin),
            ("play", Icon::Play),
            ("pause", Icon::Pause),
            ("subtitles", Icon::Subtitles),
            ("audio", Icon::Audio),
            ("menu", Icon::Menu),
        ];

        for (name, icon) in expected {
            assert_eq!(Icon::from_name(name), Some(icon), "failed for {name}");
            assert_eq!(Icon::from_name(&name.to_ascii_uppercase()), Some(icon));
            let bytes = Assets
                .load(icon.path())
                .unwrap()
                .expect("embedded icon bytes");
            let svg = std::str::from_utf8(&bytes).expect("valid utf-8 svg").trim();
            assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"));
        }

        assert_eq!(Icon::from_name("swap"), None);
        assert_eq!(Icon::from_name("nonexistent-icon"), None);
        assert_eq!(Icon::ALL.len(), super::ICONS.len());
        for &ic in Icon::ALL {
            assert_eq!(Icon::from_name(ic.name()), Some(ic));
        }
    }

    static OVERRIDE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn theme_svg_icon_overrides_use_versioned_paths_and_clear_cleanly() {
        use std::collections::BTreeMap;

        let _guard = OVERRIDE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut map = BTreeMap::new();
        let custom_svg = r#"<svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="6"/></svg>"#;
        map.insert("play".to_string(), custom_svg.to_string());
        let ver = super::set_theme_icon_overrides(Some(&map));
        let path = super::icon_path(Icon::Play);
        assert_eq!(path.as_ref(), format!("theme-icons/{ver}/play.svg"));
        let loaded = Assets.load(path.as_ref()).unwrap().expect("override bytes");
        assert_eq!(loaded.as_ref(), custom_svg.as_bytes());
        assert_eq!(super::icon_path(Icon::Pause).as_ref(), "icons/pause.svg");

        let _ = super::set_theme_icon_overrides(None);
        assert_eq!(super::icon_path(Icon::Play).as_ref(), "icons/play.svg");
    }

    #[test]
    fn theme_svg_icon_overrides_accept_case_insensitive_svg_tags() {
        use std::collections::BTreeMap;

        let _guard = OVERRIDE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut map = BTreeMap::new();
        let upper_svg = r#"<SVG viewBox="0 0 16 16"><circle cx="8" cy="8" r="6"/></SVG>"#;
        let mixed_svg =
            r#"<SvG viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12"/></sVg>"#;
        let invalid = r#"<svg viewBox="0 0 16 16">"#;
        map.insert("play".to_string(), upper_svg.to_string());
        map.insert("pause".to_string(), mixed_svg.to_string());
        map.insert("next".to_string(), invalid.to_string());

        let ver = super::set_theme_icon_overrides(Some(&map));
        let play_path = super::icon_path(Icon::Play);
        let pause_path = super::icon_path(Icon::Pause);
        assert_eq!(play_path.as_ref(), format!("theme-icons/{ver}/play.svg"));
        assert_eq!(pause_path.as_ref(), format!("theme-icons/{ver}/pause.svg"));
        assert_eq!(super::icon_path(Icon::Next).as_ref(), "icons/next.svg");
        assert_eq!(
            Assets.load(play_path.as_ref()).unwrap().unwrap().as_ref(),
            upper_svg.as_bytes()
        );
        assert_eq!(
            Assets.load(pause_path.as_ref()).unwrap().unwrap().as_ref(),
            mixed_svg.as_bytes()
        );
        let _ = super::set_theme_icon_overrides(None);
    }

    #[test]
    fn custom_theme_icons_support_up_to_128_and_resolve_via_custom_icon_path() {
        use std::collections::BTreeMap;

        let _guard = OVERRIDE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let custom_svg = r#"<svg viewBox="0 0 16 16"><path d="M2 8h12"/></svg>"#;
        let mut map = BTreeMap::new();
        for i in 0..130 {
            map.insert(format!("custom_{i:03}"), custom_svg.to_string());
        }
        let ver = super::set_theme_icon_overrides(Some(&map));
        assert_eq!(
            super::custom_icon_path("custom_000").as_deref(),
            Some(format!("theme-icons/{ver}/custom_000.svg").as_str())
        );
        assert_eq!(
            super::custom_icon_path("custom_127").as_deref(),
            Some(format!("theme-icons/{ver}/custom_127.svg").as_str())
        );
        assert_eq!(super::custom_icon_path("custom_128"), None);
        assert_eq!(
            super::custom_icon_path("play").as_deref(),
            Some("icons/play.svg")
        );
        assert_eq!(
            Assets
                .load(&format!("theme-icons/{ver}/custom_000.svg"))
                .unwrap()
                .unwrap()
                .as_ref(),
            custom_svg.as_bytes()
        );
        let _ = super::set_theme_icon_overrides(None);
        assert_eq!(super::custom_icon_path("custom_000"), None);
    }
}
