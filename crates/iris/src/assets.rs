//! Icons compiled into the binary and served to GPUI's `svg()` element.
//!
//! The SVGs in `Resources/Icons` are drawn on a 16x16 grid with square
//! corners; GPUI uses only their alpha, tinted with the element's text colour.
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, PoisonError, RwLock};

use gpui::{AssetSource, SharedString};

const MAX_THEME_ICONS: usize = 128;
const PLUGIN_ASSET_PREFIX: &str = "plugin-assets/";
const MAX_SCOPED_ASSET_BYTES: usize = 2 * 1024 * 1024;
const MAX_SCOPED_ASSETS_PER_SCOPE: usize = 512;
const MAX_SCOPED_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_SCOPE_TOKEN_LEN: usize = 128;
const MAX_SCOPED_PATH_LEN: usize = 240;

struct ContentAssetEntry {
    bytes: Arc<[u8]>,
    refcount: usize,
}

type DigestPathMap<V> = HashMap<Box<str>, HashMap<Box<str>, V>>;

#[derive(Default)]
struct ScopedAssetStore {
    /// Immutable payloads deduplicated by `(digest_hex, normalized_path)`.
    blobs: DigestPathMap<ContentAssetEntry>,
    /// Active per-scope bindings: `scope_token -> digest_hex -> normalized_path -> Arc<[u8]>`.
    scopes: HashMap<Box<str>, DigestPathMap<Arc<[u8]>>>,
    total_blob_bytes: usize,
}

/// Fast-path gate avoiding the scoped asset `RwLock` when no scoped plugin assets are registered.
static HAS_SCOPED_ASSETS: AtomicBool = AtomicBool::new(false);

static NEXT_SCOPE_ID: AtomicU64 = AtomicU64::new(1);

static SCOPED_ASSETS: LazyLock<RwLock<ScopedAssetStore>> =
    LazyLock::new(|| RwLock::new(ScopedAssetStore::default()));

/// Formats a 32-byte SHA-256 package content digest as 64 lowercase ASCII hex characters.
pub(crate) fn format_digest_hex(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Allocates a process-unique scope token with a sanitized ASCII prefix (e.g. `"win1-s42"`).
pub(crate) fn next_scope_token(prefix: &str) -> String {
    let seq = NEXT_SCOPE_ID.fetch_add(1, Ordering::Relaxed);
    let clean: String = prefix
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(64)
        .collect();
    let clean = clean.trim_matches('.');
    if clean.is_empty() {
        format!("scope-{seq}")
    } else {
        format!("{clean}-s{seq}")
    }
}

fn is_valid_scope_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_SCOPE_TOKEN_LEN
        && token != "."
        && token != ".."
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn is_valid_digest_hex(hex: &str) -> bool {
    hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_scoped_asset_path(path: &str) -> bool {
    let Some(rel) = path.strip_prefix("assets/") else {
        return false;
    };
    if rel.is_empty()
        || path.len() > MAX_SCOPED_PATH_LEN
        || !path.is_ascii()
        || rel.ends_with('/')
        || rel.contains('\\')
    {
        return false;
    }
    let mut seg_count = 0usize;
    for seg in rel.split('/') {
        seg_count += 1;
        if seg_count > 16
            || seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.ends_with('.')
            || !seg
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        {
            return false;
        }
    }
    true
}

/// Builds a canonical content-addressed plugin asset URI:
/// `"plugin-assets/{scope_token}/{digest_hex}/{normalized_path}"`.
///
/// Returns `None` if any component fails strict validation.
pub(crate) fn scoped_asset_path(
    scope_token: &str,
    digest_hex: &str,
    normalized_path: &str,
) -> Option<SharedString> {
    if !is_valid_scope_token(scope_token)
        || !is_valid_digest_hex(digest_hex)
        || !is_valid_scoped_asset_path(normalized_path)
    {
        return None;
    }
    Some(SharedString::from(format!(
        "{PLUGIN_ASSET_PREFIX}{scope_token}/{digest_hex}/{normalized_path}"
    )))
}

/// Registers immutable bytes for `(scope_token, digest_hex, normalized_path)` and returns its
/// GPUI asset URI `"plugin-assets/{scope_token}/{digest_hex}/{normalized_path}"`.
///
/// Payloads are deduplicated globally by `(digest_hex, normalized_path)` using immutable
/// `Arc<[u8]>` buffers. Rejects invalid addresses, oversized payloads, per-scope/global quota
/// overflow, or conflicting bytes for an already-registered `(digest_hex, normalized_path)`.
pub(crate) fn register_scoped_asset(
    scope_token: &str,
    digest_hex: &str,
    normalized_path: &str,
    bytes: impl Into<Arc<[u8]>>,
) -> Option<SharedString> {
    let uri = scoped_asset_path(scope_token, digest_hex, normalized_path)?;
    let bytes: Arc<[u8]> = bytes.into();
    if bytes.len() > MAX_SCOPED_ASSET_BYTES {
        return None;
    }

    let mut guard = SCOPED_ASSETS
        .write()
        .unwrap_or_else(PoisonError::into_inner);

    // Check existing binding in this scope first (idempotent only for identical bytes).
    if let Some(existing) = guard
        .scopes
        .get(scope_token)
        .and_then(|by_digest| by_digest.get(digest_hex))
        .and_then(|by_path| by_path.get(normalized_path))
    {
        return (existing.as_ref() == bytes.as_ref()).then_some(uri);
    }

    // Enforce per-scope entry ceiling.
    let scope_count: usize = guard
        .scopes
        .get(scope_token)
        .map(|by_digest| by_digest.values().map(HashMap::len).sum())
        .unwrap_or(0);
    if scope_count >= MAX_SCOPED_ASSETS_PER_SCOPE {
        return None;
    }

    // Deduplicate against existing immutable blob for `(digest_hex, normalized_path)`.
    let shared_bytes = if let Some(entry) = guard
        .blobs
        .get_mut(digest_hex)
        .and_then(|by_path| by_path.get_mut(normalized_path))
    {
        if entry.bytes.as_ref() != bytes.as_ref() {
            return None;
        }
        entry.refcount = entry.refcount.checked_add(1)?;
        Arc::clone(&entry.bytes)
    } else {
        let next_total = guard.total_blob_bytes.checked_add(bytes.len())?;
        if next_total > MAX_SCOPED_TOTAL_BYTES {
            return None;
        }
        guard.total_blob_bytes = next_total;
        guard
            .blobs
            .entry(Box::<str>::from(digest_hex))
            .or_default()
            .insert(
                Box::<str>::from(normalized_path),
                ContentAssetEntry {
                    bytes: Arc::clone(&bytes),
                    refcount: 1,
                },
            );
        bytes
    };

    guard
        .scopes
        .entry(Box::<str>::from(scope_token))
        .or_default()
        .entry(Box::<str>::from(digest_hex))
        .or_default()
        .insert(Box::<str>::from(normalized_path), shared_bytes);
    HAS_SCOPED_ASSETS.store(true, Ordering::Release);
    Some(uri)
}

/// Releases all scoped assets bound to `scope_token`.
///
/// Subsequent `Assets::load` calls for any URI under `scope_token` immediately return `Ok(None)`
/// and never fall back to another scope, digest, or built-in icon.
pub(crate) fn release_scoped_assets(scope_token: &str) {
    if !HAS_SCOPED_ASSETS.load(Ordering::Acquire) {
        return;
    }
    let mut guard = SCOPED_ASSETS
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    let store = &mut *guard;
    let Some(by_digest) = store.scopes.remove(scope_token) else {
        return;
    };
    for (digest_hex, by_path) in by_digest {
        let mut remove_digest = false;
        if let Some(blob_paths) = store.blobs.get_mut(digest_hex.as_ref()) {
            for (path, _) in by_path {
                let mut remove_path = false;
                if let Some(entry) = blob_paths.get_mut(path.as_ref()) {
                    entry.refcount = entry.refcount.saturating_sub(1);
                    if entry.refcount == 0 {
                        store.total_blob_bytes =
                            store.total_blob_bytes.saturating_sub(entry.bytes.len());
                        remove_path = true;
                    }
                }
                if remove_path {
                    blob_paths.remove(path.as_ref());
                }
            }
            remove_digest = blob_paths.is_empty();
        }
        if remove_digest {
            store.blobs.remove(digest_hex.as_ref());
        }
    }
    HAS_SCOPED_ASSETS.store(!store.scopes.is_empty(), Ordering::Release);
}

/// RAII lease owning a `scope_token` in the scoped plugin asset registry.
/// Dropping the lease automatically calls [`release_scoped_assets`].
#[derive(Debug)]
pub(crate) struct ScopedAssetLease {
    scope_token: String,
}

impl ScopedAssetLease {
    /// Creates a lease with an explicit validated `scope_token`.
    #[cfg(test)]
    pub(crate) fn new(scope_token: impl Into<String>) -> Option<Self> {
        let scope_token = scope_token.into();
        is_valid_scope_token(&scope_token).then_some(Self { scope_token })
    }

    /// Creates a lease backed by a fresh process-unique scope token.
    pub(crate) fn unique(prefix: &str) -> Self {
        Self {
            scope_token: next_scope_token(prefix),
        }
    }

    #[cfg(test)]
    pub(crate) fn scope_token(&self) -> &str {
        &self.scope_token
    }

    pub(crate) fn register(
        &self,
        digest_hex: &str,
        normalized_path: &str,
        bytes: impl Into<Arc<[u8]>>,
    ) -> Option<SharedString> {
        register_scoped_asset(&self.scope_token, digest_hex, normalized_path, bytes)
    }

    pub(crate) fn path(&self, digest_hex: &str, normalized_path: &str) -> Option<SharedString> {
        scoped_asset_path(&self.scope_token, digest_hex, normalized_path)
    }
}

impl Drop for ScopedAssetLease {
    fn drop(&mut self) {
        release_scoped_assets(&self.scope_token);
    }
}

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
        guard.version = guard.version.checked_add(1).unwrap_or(1);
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
    // Keep this host-provided icon explicitly referenced for source-asset audits;
    // plugin SourceEntryAction icons are resolved by name at runtime.
    if trimmed.eq_ignore_ascii_case("message-circle") {
        return Some(icon_path(Icon::MessageCircle));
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
    AlignLeft => "align-left",
    AlignRight => "align-right",
    AlignCenter => "align-center",
    Crop => "crop",
    CopyImage => "copy-image",
    FilePath => "file-path",
    DeleteImage => "delete-image",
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
    Expand => "expand",
    Preview => "preview",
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
    MessageCircle => "message-circle",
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
        if let Some(rest) = path.strip_prefix(PLUGIN_ASSET_PREFIX)
            && let Some((scope_token, after_scope)) = rest.split_once('/')
            && let Some((digest_hex, normalized_path)) = after_scope.split_once('/')
            && is_valid_scope_token(scope_token)
            && is_valid_digest_hex(digest_hex)
            && is_valid_scoped_asset_path(normalized_path)
            && HAS_SCOPED_ASSETS.load(Ordering::Acquire)
        {
            let guard = SCOPED_ASSETS.read().unwrap_or_else(PoisonError::into_inner);
            if let Some(bytes) = guard
                .scopes
                .get(scope_token)
                .and_then(|by_digest| by_digest.get(digest_hex))
                .and_then(|by_path| by_path.get(normalized_path))
            {
                return Ok(Some(Cow::Owned(bytes.to_vec())));
            }
            return Ok(None);
        }
        if let Some(rest) = path.strip_prefix("theme-icons/")
            && let Some((ver_str, file_name)) = rest.split_once('/')
            && let Some(name) = file_name.strip_suffix(".svg")
            && !name.contains('/')
            && !ver_str.is_empty()
            && !ver_str.starts_with('0')
            && ver_str.bytes().all(|b| b.is_ascii_digit())
            && let Ok(ver) = ver_str.parse::<u64>()
            && HAS_THEME_ICONS.load(Ordering::Acquire)
        {
            let guard = THEME_ICONS.read().unwrap_or_else(PoisonError::into_inner);
            if guard.version == ver
                && let Some(bytes) = guard.icons.get(name)
            {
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
            ("message-circle", Icon::MessageCircle),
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

    #[test]
    fn old_theme_icon_version_returns_none_after_theme_change() {
        use std::collections::BTreeMap;

        let _guard = OVERRIDE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let svg_v1 = r#"<svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="3"/></svg>"#;
        let svg_v2 = r#"<svg viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12"/></svg>"#;

        let mut map_v1 = BTreeMap::new();
        map_v1.insert("play".to_string(), svg_v1.to_string());
        let ver1 = super::set_theme_icon_overrides(Some(&map_v1));
        let path_v1 = super::icon_path(Icon::Play);
        assert_eq!(path_v1.as_ref(), format!("theme-icons/{ver1}/play.svg"));
        assert_eq!(
            Assets.load(path_v1.as_ref()).unwrap().unwrap().as_ref(),
            svg_v1.as_bytes()
        );

        let mut map_v2 = BTreeMap::new();
        map_v2.insert("play".to_string(), svg_v2.to_string());
        let ver2 = super::set_theme_icon_overrides(Some(&map_v2));
        assert_ne!(ver1, ver2);
        let path_v2 = super::icon_path(Icon::Play);
        assert_eq!(path_v2.as_ref(), format!("theme-icons/{ver2}/play.svg"));

        // Old version URI must NEVER return version 2's bytes.
        assert_eq!(Assets.load(path_v1.as_ref()).unwrap(), None);
        // Leading-zero or malformed version prefixes must also be rejected.
        assert_eq!(
            Assets
                .load(&format!("theme-icons/0{ver2}/play.svg"))
                .unwrap(),
            None
        );
        assert_eq!(
            Assets
                .load(&format!("theme-icons/+{ver2}/play.svg"))
                .unwrap(),
            None
        );
        // Active version URI still returns version 2's bytes.
        assert_eq!(
            Assets.load(path_v2.as_ref()).unwrap().unwrap().as_ref(),
            svg_v2.as_bytes()
        );

        let _ = super::set_theme_icon_overrides(None);
        assert_eq!(Assets.load(path_v2.as_ref()).unwrap(), None);
    }

    #[test]
    fn scoped_assets_isolate_same_named_files_across_packages_and_reloads() {
        let digest_a1 = super::format_digest_hex(&[0x11; 32]);
        let digest_a2 = super::format_digest_hex(&[0x22; 32]);
        let digest_a3 = super::format_digest_hex(&[0x33; 32]);
        let digest_b = super::format_digest_hex(&[0xbb; 32]);

        let bytes_a1 = b"<svg id=\"a1\"></svg>".to_vec();
        let bytes_a2 = b"<svg id=\"a2\"></svg>".to_vec();
        let bytes_a3 = b"<svg id=\"a3\"></svg>".to_vec();
        let bytes_b = b"<svg id=\"b\"></svg>".to_vec();

        let scope_a1 = super::next_scope_token("win1-pkg-a");
        let scope_b = super::next_scope_token("win2-pkg-b");

        let uri_a1 = super::register_scoped_asset(
            &scope_a1,
            &digest_a1,
            "assets/play.svg",
            bytes_a1.clone(),
        )
        .expect("register A1");
        let uri_b =
            super::register_scoped_asset(&scope_b, &digest_b, "assets/play.svg", bytes_b.clone())
                .expect("register B");

        assert_eq!(
            uri_a1.as_ref(),
            format!("plugin-assets/{scope_a1}/{digest_a1}/assets/play.svg")
        );
        assert_eq!(
            uri_b.as_ref(),
            format!("plugin-assets/{scope_b}/{digest_b}/assets/play.svg")
        );

        // Package A and Package B simultaneously resolve their own `assets/play.svg` bytes.
        assert_eq!(
            Assets.load(uri_a1.as_ref()).unwrap().unwrap().as_ref(),
            bytes_a1.as_slice()
        );
        assert_eq!(
            Assets.load(uri_b.as_ref()).unwrap().unwrap().as_ref(),
            bytes_b.as_slice()
        );

        // Reload A twice: A1 -> A2 -> A3.
        super::release_scoped_assets(&scope_a1);
        let scope_a2 = super::next_scope_token("win1-pkg-a");
        let uri_a2 = super::register_scoped_asset(
            &scope_a2,
            &digest_a2,
            "assets/play.svg",
            bytes_a2.clone(),
        )
        .expect("register A2");
        assert_eq!(Assets.load(uri_a1.as_ref()).unwrap(), None);
        assert_eq!(
            Assets.load(uri_a2.as_ref()).unwrap().unwrap().as_ref(),
            bytes_a2.as_slice()
        );

        super::release_scoped_assets(&scope_a2);
        let scope_a3 = super::next_scope_token("win1-pkg-a");
        let uri_a3 = super::register_scoped_asset(
            &scope_a3,
            &digest_a3,
            "assets/play.svg",
            bytes_a3.clone(),
        )
        .expect("register A3");

        // Old A1 and A2 URIs MUST return None (never B's bytes and never A3's bytes).
        assert_eq!(Assets.load(uri_a1.as_ref()).unwrap(), None);
        assert_eq!(Assets.load(uri_a2.as_ref()).unwrap(), None);
        // Active A3 and B URIs still return their exact immutable bytes.
        assert_eq!(
            Assets.load(uri_a3.as_ref()).unwrap().unwrap().as_ref(),
            bytes_a3.as_slice()
        );
        assert_eq!(
            Assets.load(uri_b.as_ref()).unwrap().unwrap().as_ref(),
            bytes_b.as_slice()
        );
        // Cross-scope URI mismatch must NEVER read another package's blob.
        let cross_uri = format!("plugin-assets/{scope_b}/{digest_a3}/assets/play.svg");
        assert_eq!(Assets.load(&cross_uri).unwrap(), None);

        super::release_scoped_assets(&scope_a3);
        super::release_scoped_assets(&scope_b);
        assert_eq!(Assets.load(uri_a3.as_ref()).unwrap(), None);
        assert_eq!(Assets.load(uri_b.as_ref()).unwrap(), None);
    }

    #[test]
    fn scoped_asset_lease_deduplicates_bytes_and_releases_on_drop() {
        let digest = super::format_digest_hex(&[0x5a; 32]);
        let svg = b"<svg id=\"shared\"></svg>".to_vec();

        let lease1 = super::ScopedAssetLease::unique("win1");
        let lease2 = super::ScopedAssetLease::unique("win2");
        let uri1 = lease1
            .register(&digest, "assets/icons/play.svg", svg.clone())
            .expect("lease1 register");
        let uri2 = lease2
            .register(&digest, "assets/icons/play.svg", svg.clone())
            .expect("lease2 register");
        assert_eq!(
            lease1.path(&digest, "assets/icons/play.svg").as_ref(),
            Some(&uri1)
        );
        assert_eq!(
            lease2.path(&digest, "assets/icons/play.svg").as_ref(),
            Some(&uri2)
        );

        // Verify both scopes point to the exact same deduplicated Arc<[u8]> allocation.
        {
            let guard = super::SCOPED_ASSETS
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let arc1 = guard
                .scopes
                .get(lease1.scope_token())
                .unwrap()
                .get(digest.as_str())
                .unwrap()
                .get("assets/icons/play.svg")
                .unwrap();
            let arc2 = guard
                .scopes
                .get(lease2.scope_token())
                .unwrap()
                .get(digest.as_str())
                .unwrap()
                .get("assets/icons/play.svg")
                .unwrap();
            assert!(std::sync::Arc::ptr_eq(arc1, arc2));
            let entry = guard
                .blobs
                .get(digest.as_str())
                .unwrap()
                .get("assets/icons/play.svg")
                .unwrap();
            assert_eq!(entry.refcount, 2);
        }

        drop(lease1);
        assert_eq!(Assets.load(uri1.as_ref()).unwrap(), None);
        assert_eq!(
            Assets.load(uri2.as_ref()).unwrap().unwrap().as_ref(),
            svg.as_slice()
        );

        drop(lease2);
        assert_eq!(Assets.load(uri2.as_ref()).unwrap(), None);
        let guard = super::SCOPED_ASSETS
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(!guard.blobs.contains_key(digest.as_str()));
    }

    #[test]
    fn scoped_assets_reject_invalid_addresses_and_digest_byte_mutation() {
        let valid_digest = super::format_digest_hex(&[0x7c; 32]);
        let lease = super::ScopedAssetLease::unique("win-check");

        // Invalid scope tokens.
        assert!(super::ScopedAssetLease::new("").is_none());
        assert!(super::ScopedAssetLease::new("..").is_none());
        assert!(super::ScopedAssetLease::new("bad/scope").is_none());
        assert_eq!(
            super::scoped_asset_path("bad/scope", &valid_digest, "assets/play.svg"),
            None
        );

        // Invalid digests (wrong length or uppercase).
        assert_eq!(lease.path("abc123", "assets/play.svg"), None);
        assert_eq!(
            lease.path(&valid_digest.to_ascii_uppercase(), "assets/play.svg"),
            None
        );

        // Invalid asset paths.
        for bad in [
            "play.svg",
            "/assets/play.svg",
            "assets/",
            "assets/play.svg/",
            "assets/../secret.svg",
            "assets//play.svg",
            "assets/a\\b.svg",
            "assets/play.svg.",
        ] {
            assert_eq!(
                lease.path(&valid_digest, bad),
                None,
                "expected None for {bad}"
            );
        }

        // Immutability: registering different bytes for the same `(digest, path)` must fail.
        let uri = lease
            .register(&valid_digest, "assets/play.svg", b"<svg>one</svg>".to_vec())
            .expect("first register");
        let other = super::ScopedAssetLease::unique("win-other");
        assert_eq!(
            other.register(&valid_digest, "assets/play.svg", b"<svg>two</svg>".to_vec()),
            None
        );
        // Same scope with different bytes must also fail and keep original bytes intact.
        assert_eq!(
            lease.register(&valid_digest, "assets/play.svg", b"<svg>two</svg>".to_vec()),
            None
        );
        assert_eq!(
            Assets.load(uri.as_ref()).unwrap().unwrap().as_ref(),
            b"<svg>one</svg>"
        );
    }
}
