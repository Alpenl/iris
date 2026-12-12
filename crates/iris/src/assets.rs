//! Icons compiled into the binary and served to GPUI's `svg()` element.
//!
//! The SVGs in `Resources/Icons` are drawn on a 16x16 grid with square
//! corners; GPUI uses only their alpha, tinted with the element's text colour.
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, PoisonError, RwLock};

use gpui::{AssetSource, SharedString};

const MAX_THEME_ICONS: usize = 128;

struct ThemeIconPack {
    version: u64,
    builtin_paths: [Option<SharedString>; ICON_COUNT],
    custom_paths: HashMap<String, SharedString>,
    icons: BTreeMap<String, Vec<u8>>,
}

impl Default for ThemeIconPack {
    fn default() -> Self {
        Self {
            version: 0,
            builtin_paths: [const { None }; ICON_COUNT],
            custom_paths: HashMap::new(),
            icons: BTreeMap::new(),
        }
    }
}

/// Fast-path gate avoiding the global `RwLock` on every icon render when no theme overrides exist.
static HAS_THEME_ICONS: AtomicBool = AtomicBool::new(false);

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
        let ver = guard.version;
        let mut builtin_paths = [const { None }; ICON_COUNT];
        let mut custom_paths = HashMap::with_capacity(next.len());
        for name in next.keys() {
            let asset_path = SharedString::from(format!("theme-icons/{ver}/{name}.svg"));
            if let Some(icon) = Icon::from_exact_name(name) {
                builtin_paths[icon.index()] = Some(asset_path);
            } else {
                custom_paths.insert(name.clone(), asset_path);
            }
        }
        guard.builtin_paths = builtin_paths;
        guard.custom_paths = custom_paths;
        guard.icons = next;
        HAS_THEME_ICONS.store(!guard.icons.is_empty(), Ordering::Release);
    }
    guard.version
}

/// Returns the active GPUI asset path for `icon`, resolving to a versioned
/// `"theme-icons/{version}/{name}.svg"` override when provided by the active theme.
#[inline]
pub(crate) fn icon_path(icon: Icon) -> SharedString {
    if !HAS_THEME_ICONS.load(Ordering::Acquire) {
        return SharedString::new_static(icon.path());
    }
    let guard = THEME_ICONS.read().unwrap_or_else(PoisonError::into_inner);
    guard.builtin_paths[icon.index()]
        .clone()
        .unwrap_or_else(|| SharedString::new_static(icon.path()))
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
    if !HAS_THEME_ICONS.load(Ordering::Acquire) {
        return None;
    }
    let guard = THEME_ICONS.read().unwrap_or_else(PoisonError::into_inner);
    if let Some(path) = guard.custom_paths.get(trimmed) {
        return Some(path.clone());
    }
    if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
        let key = trimmed.to_ascii_lowercase();
        guard.custom_paths.get(&key).cloned()
    } else {
        None
    }
}

macro_rules! icons {
    ($($variant:ident => $file:literal),* $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        #[repr(u8)]
        pub(crate) enum Icon {
            $($variant),*
        }

        const ICON_COUNT: usize = [$(Icon::$variant),*].len();

        impl Icon {
            #[cfg(test)]
            pub(crate) const ALL: &'static [Self] = &[$(Self::$variant),*];

            #[inline]
            const fn index(self) -> usize {
                self as usize
            }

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

            fn from_exact_name(name: &str) -> Option<Self> {
                match name {
                    $($file => Some(Icon::$variant),)*
                    _ => None,
                }
            }

            pub(crate) fn from_name(name: &str) -> Option<Self> {
                let normalized = name.trim();
                let bytes = normalized.as_bytes();
                if bytes.is_empty() || bytes.len() > 24 {
                    return None;
                }
                if !bytes.iter().any(u8::is_ascii_uppercase) {
                    return match normalized {
                        $($file => Some(Icon::$variant),)*
                        "star_fill" => Some(Icon::StarFill),
                        _ => None,
                    };
                }
                let mut lower = [0u8; 24];
                for (dst, &src) in lower.iter_mut().zip(bytes.iter()) {
                    *dst = src.to_ascii_lowercase();
                }
                // SAFETY: `normalized` is valid UTF-8 and `to_ascii_lowercase` only maps
                // ASCII bytes `A..=Z` to `a..=z`, preserving UTF-8 validity.
                let lower_str = std::str::from_utf8(&lower[..bytes.len()]).ok()?;
                match lower_str {
                    $($file => Some(Icon::$variant),)*
                    "star_fill" => Some(Icon::StarFill),
                    _ => None,
                }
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
    RepeatOne => "repeat-one",
    Shuffle => "shuffle",
    PlayNext => "play-next",
    Rotate => "rotate",
    Close => "close",
    Minimize => "minimize",
    Maximize => "maximize",
    Restore => "restore",
    Frameless => "frameless",
    Check => "check",
    Pin => "pin",
    PinFill => "pin-fill",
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
        if let Some(name) = path
            .strip_prefix("icons/")
            .and_then(|s| s.strip_suffix(".svg"))
        {
            return Ok(Icon::from_exact_name(name).map(|icon| Cow::Borrowed(ICONS[icon.index()].1)));
        }
        if let Some(rest) = path.strip_prefix("theme-icons/")
            && let Some((_, file_name)) = rest.split_once('/')
            && let Some(name) = file_name.strip_suffix(".svg")
            && HAS_THEME_ICONS.load(Ordering::Acquire)
        {
            let guard = THEME_ICONS.read().unwrap_or_else(PoisonError::into_inner);
            if let Some(bytes) = guard.icons.get(name) {
                return Ok(Some(Cow::Owned(bytes.clone())));
            }
        }
        Ok(None)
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
            ("repeat-one", Icon::RepeatOne),
            ("shuffle", Icon::Shuffle),
            ("play-next", Icon::PlayNext),
            ("aspect", Icon::Aspect),
            ("rotate", Icon::Rotate),
            ("info", Icon::Info),
            ("settings", Icon::Settings),
            ("search", Icon::Search),
            ("folder", Icon::Folder),
            ("pin", Icon::Pin),
            ("frameless", Icon::Frameless),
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
            super::custom_icon_path("custom_000"),
            Some(format!("theme-icons/{ver}/custom_000.svg").into())
        );
        assert_eq!(
            super::custom_icon_path("custom_127"),
            Some(format!("theme-icons/{ver}/custom_127.svg").into())
        );
        assert_eq!(super::custom_icon_path("custom_128"), None);
        assert_eq!(
            super::custom_icon_path("play"),
            Some("icons/play.svg".into())
        );
        assert_eq!(
            Assets
                .load(&format!("theme-icons/{ver}/custom_000.svg"))
                .unwrap()
                .unwrap()
                .as_ref(),
            custom_svg.as_bytes()
        );
        assert_eq!(
            super::custom_icon_path("CUSTOM_000"),
            Some(format!("theme-icons/{ver}/custom_000.svg").into())
        );
        assert_eq!(Icon::from_name("a-very-long-nonexistent-icon-name"), None);
        let _ = super::set_theme_icon_overrides(None);
        assert_eq!(super::custom_icon_path("custom_000"), None);
    }
}
