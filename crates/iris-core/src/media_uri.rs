//! Four-primitive unified media addressing (`Local`, `Archive`, `HttpUrl`, `Plugin`).

use std::fmt;
use std::path::{Path, PathBuf};

#[cfg(windows)]
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use url::Url;

pub use crate::plugin_ids::WEBDAV_PLUGIN_ID;

fn contains_forbidden_url_char(raw: &str) -> bool {
    has_malformed_percent_escape(raw)
        || crate::text::has_control_or_bidi(raw)
        || percent_decode_str(raw)
            .decode_utf8()
            .is_ok_and(|decoded| crate::text::has_control_or_bidi(&decoded))
}

/// Validate the HTTP identity separately from whether it may leave this profile.
pub(crate) fn parse_http_identity(raw: &str) -> Option<Url> {
    Url::parse(raw).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && !contains_forbidden_url_char(raw)
    })
}

pub(crate) fn has_malformed_percent_escape(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.iter().enumerate().any(|(index, &byte)| {
        byte == b'%'
            && (index + 2 >= bytes.len()
                || !bytes[index + 1].is_ascii_hexdigit()
                || !bytes[index + 2].is_ascii_hexdigit())
    })
}

/// Strict component encoding set (encodes `/`, `?`, `#`, `%`, `:`, `@`, spaces, etc.).
const COMPONENT_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'&')
    .add(b'+')
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'<')
    .add(b'=')
    .add(b'>')
    .add(b'?')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// Unified identifier for local files, read-only archive entries, direct HTTP(S) streams, and `MediaSource` plugin items.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MediaUri {
    Local(PathBuf),
    Archive {
        archive: PathBuf,
        entry: String,
    },
    HttpUrl(String),
    Plugin {
        plugin_id: String,
        source_id: String,
        entry_id: String,
    },
}

#[cfg(unix)]
#[inline]
pub(crate) fn clean_unix_file_uri_path(path: &Path) -> Option<&str> {
    let raw = path.to_str()?;
    let bytes = raw.as_bytes();
    if bytes.first() != Some(&b'/') {
        return None;
    }
    if bytes.len() == 1 {
        return Some(raw);
    }
    if bytes[1] == b'/' {
        return None;
    }
    let mut seg_start = 1usize;
    for (i, &b) in bytes.iter().enumerate().skip(1) {
        if b == b'/' {
            let seg = &bytes[seg_start..i];
            if seg.is_empty() || seg == b"." || seg == b".." {
                return None;
            }
            seg_start = i + 1;
        } else if !(b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')) {
            return None;
        }
    }
    let last = &bytes[seg_start..];
    if last.is_empty() || last == b"." || last == b".." {
        return None;
    }
    Some(raw)
}

#[inline]
fn is_unencoded_component(s: &str) -> bool {
    s.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'~' | b'!' | b'$' | b'\'' | b'(' | b')' | b'*' | b','
            )
    })
}

impl MediaUri {
    /// Constructs a normalized [`MediaUri::Archive`] identifier.
    pub fn archive(archive: impl Into<PathBuf>, entry: impl Into<String>) -> Self {
        Self::Archive {
            archive: crate::library::strip_windows_verbatim_disk(archive.into()),
            entry: entry.into(),
        }
    }

    /// Checks non-local URI components (`Archive`, `HttpUrl`, and `Plugin` fields) for display
    /// control or bidi override characters before canonical percent-encoding.
    /// Local paths are hex/percent encoded in TSV and may legally contain tabs or
    /// newlines on Unix, so `Local(_)` returns `false`.
    pub(crate) fn has_forbidden_non_local_char(&self) -> bool {
        match self {
            MediaUri::Local(_) => false,
            MediaUri::Archive { archive, entry } => {
                crate::text::has_control_or_bidi(&archive.to_string_lossy())
                    || crate::text::has_control_or_bidi(entry)
            }
            MediaUri::HttpUrl(raw) => crate::text::has_control_or_bidi(raw),
            MediaUri::Plugin {
                plugin_id,
                source_id,
                entry_id,
            } => [plugin_id, source_id, entry_id]
                .into_iter()
                .any(|part| crate::text::has_control_or_bidi(part)),
        }
    }

    /// Checks all URI components — including local paths — for display control or
    /// Unicode bidi override characters (used by JSON bookmark and backup stores).
    pub(crate) fn has_control_or_bidi(&self) -> bool {
        match self {
            MediaUri::Local(path) => crate::text::has_control_or_bidi(&path.to_string_lossy()),
            MediaUri::Archive { .. } | MediaUri::HttpUrl(_) | MediaUri::Plugin { .. } => {
                self.has_forbidden_non_local_char()
            }
        }
    }

    /// Invokes `f` with the canonical [`Self::to_uri_string`] representation, using a stack
    /// buffer to avoid heap allocation for common local paths, HTTP URLs, and plugin URIs.
    pub(crate) fn with_uri_str<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        const STACK_CAP: usize = 512;
        match self {
            MediaUri::Local(path) => {
                #[cfg(not(unix))]
                let _ = path;
                #[cfg(unix)]
                if let Some(raw) = clean_unix_file_uri_path(path)
                    && 7 + raw.len() <= STACK_CAP
                {
                    let mut buf = [0u8; STACK_CAP];
                    buf[..7].copy_from_slice(b"file://");
                    buf[7..7 + raw.len()].copy_from_slice(raw.as_bytes());
                    let s = std::str::from_utf8(&buf[..7 + raw.len()]).expect("ASCII file URI");
                    return f(s);
                }
                let owned = self.to_uri_string();
                f(&owned)
            }
            MediaUri::Archive { .. } => {
                let owned = self.to_uri_string();
                f(&owned)
            }
            MediaUri::HttpUrl(url) => f(url.trim_end_matches([' ', '\t', '\r', '\n'])),
            MediaUri::Plugin {
                plugin_id,
                source_id,
                entry_id,
            } => {
                let total = 14 + plugin_id.len() + 1 + source_id.len() + 1 + entry_id.len();
                if total <= STACK_CAP
                    && is_unencoded_component(plugin_id)
                    && is_unencoded_component(source_id)
                    && is_unencoded_component(entry_id)
                {
                    let mut buf = [0u8; STACK_CAP];
                    let mut pos = 0;
                    for piece in [
                        b"iris-plugin://".as_slice(),
                        plugin_id.as_bytes(),
                        b"/".as_slice(),
                        source_id.as_bytes(),
                        b"/".as_slice(),
                        entry_id.as_bytes(),
                    ] {
                        buf[pos..pos + piece.len()].copy_from_slice(piece);
                        pos += piece.len();
                    }
                    let s = std::str::from_utf8(&buf[..pos]).expect("ASCII plugin URI");
                    return f(s);
                }
                let owned = self.to_uri_string();
                f(&owned)
            }
        }
    }

    /// Serializes this [`MediaUri`] into a canonical string representation that roundtrips via [`MediaUri::parse`].
    pub fn to_uri_string(&self) -> String {
        match self {
            MediaUri::Local(path) => {
                #[cfg(unix)]
                if let Some(raw) = clean_unix_file_uri_path(path) {
                    let mut out = String::with_capacity(7 + raw.len());
                    out.push_str("file://");
                    out.push_str(raw);
                    return out;
                }
                #[cfg(windows)]
                let normalized = crate::library::windows_unverbatim_path(path);
                #[cfg(windows)]
                let path = normalized.as_deref().unwrap_or(path);
                if path.is_absolute()
                    && let Ok(url) = Url::from_file_path(path)
                    && url
                        .path()
                        .strip_prefix('/')
                        .is_some_and(valid_file_url_tail)
                    && Self::decode_local_file_url(&url).as_deref() == Some(path)
                {
                    return url.into();
                }
                if let Some(raw) = path.to_str()
                    && !path.is_absolute()
                    && !starts_with_known_scheme(raw)
                {
                    return raw.to_owned();
                }
                #[cfg(unix)]
                {
                    use std::os::unix::ffi::OsStrExt;
                    let encoded = percent_encoding::percent_encode(
                        path.as_os_str().as_bytes(),
                        COMPONENT_ENCODE_SET,
                    );
                    format!("iris-local:{encoded}")
                }
                #[cfg(windows)]
                {
                    use std::os::windows::ffi::OsStrExt;
                    if let Some(raw) = path.to_str() {
                        format!(
                            "iris-local:{}",
                            utf8_percent_encode(raw, COMPONENT_ENCODE_SET)
                        )
                    } else {
                        let bytes: Vec<u8> = path
                            .as_os_str()
                            .encode_wide()
                            .flat_map(u16::to_le_bytes)
                            .collect();
                        let mut encoded = String::from("iris-local-windows:");
                        URL_SAFE_NO_PAD.encode_string(bytes, &mut encoded);
                        encoded
                    }
                }
                #[cfg(not(any(unix, windows)))]
                {
                    format!(
                        "iris-local:{}",
                        utf8_percent_encode(&path.to_string_lossy(), COMPONENT_ENCODE_SET)
                    )
                }
            }
            MediaUri::Archive { archive, entry } => {
                let archive_uri = MediaUri::Local(archive.clone()).to_uri_string();
                if archive_uri.is_empty() || entry.is_empty() {
                    return String::new();
                }
                format!(
                    "iris-archive://{}/{}",
                    utf8_percent_encode(&archive_uri, COMPONENT_ENCODE_SET),
                    utf8_percent_encode(entry, COMPONENT_ENCODE_SET),
                )
            }
            MediaUri::HttpUrl(url) => url.trim_end_matches([' ', '\t', '\r', '\n']).to_owned(),
            MediaUri::Plugin {
                plugin_id,
                source_id,
                entry_id,
            } => format!(
                "iris-plugin://{}/{}/{}",
                utf8_percent_encode(plugin_id, COMPONENT_ENCODE_SET),
                utf8_percent_encode(source_id, COMPONENT_ENCODE_SET),
                utf8_percent_encode(entry_id, COMPONENT_ENCODE_SET),
            ),
        }
    }

    /// Parses a canonical URI string (`file://`, `iris-plugin://`, `http(s)://`) or local path.
    pub fn parse(s: &str) -> Self {
        if let Some(rest) = strip_prefix_ci(s, "iris-archive://") {
            let parsed = (|| -> Option<(PathBuf, String)> {
                let (enc_archive, enc_entry) = rest.split_once('/')?;
                if enc_archive.is_empty()
                    || enc_entry.is_empty()
                    || enc_entry.contains('/')
                    || has_malformed_percent_escape(enc_archive)
                    || has_malformed_percent_escape(enc_entry)
                {
                    return None;
                }
                let archive_str = percent_decode_str(enc_archive).decode_utf8().ok()?;
                let entry = percent_decode_str(enc_entry)
                    .decode_utf8()
                    .ok()?
                    .into_owned();
                if crate::archive::validate_entry_path(&entry).is_err() {
                    return None;
                }
                let MediaUri::Local(archive) = MediaUri::parse(&archive_str) else {
                    return None;
                };
                if archive.as_os_str().is_empty() {
                    return None;
                }
                Some((archive, entry))
            })();
            return match parsed {
                Some((archive, entry)) => MediaUri::archive(archive, entry),
                None => MediaUri::Archive {
                    archive: PathBuf::new(),
                    entry: String::new(),
                },
            };
        }

        if let Some(rest) = strip_prefix_ci(s, "iris-plugin://") {
            let mut parts = rest.splitn(3, '/');
            let plugin_id = parts
                .next()
                .and_then(|p| percent_decode_str(p).decode_utf8().ok())
                .map(|p| p.into_owned())
                .unwrap_or_default();
            let source_id = parts
                .next()
                .and_then(|p| percent_decode_str(p).decode_utf8().ok())
                .map(|p| p.into_owned())
                .unwrap_or_default();
            let entry_id = parts
                .next()
                .and_then(|p| percent_decode_str(p).decode_utf8().ok())
                .map(|p| p.into_owned())
                .unwrap_or_default();
            return MediaUri::Plugin {
                plugin_id,
                source_id,
                entry_id,
            };
        }

        if strip_prefix_ci(s, "http://").is_some() || strip_prefix_ci(s, "https://").is_some() {
            return MediaUri::HttpUrl(s.trim_end_matches([' ', '\t', '\r', '\n']).to_string());
        }

        if let Some(enc_local) = strip_prefix_ci(s, "iris-local:") {
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStringExt;
                let bytes: Vec<u8> = percent_decode_str(enc_local).collect();
                if !bytes.is_empty() && !bytes.contains(&0) {
                    return Self::from(PathBuf::from(std::ffi::OsString::from_vec(bytes)));
                }
            }
            #[cfg(not(unix))]
            if let Ok(decoded) = percent_decode_str(enc_local).decode_utf8()
                && !decoded.is_empty()
                && !decoded.contains('\0')
            {
                return Self::from(PathBuf::from(decoded.into_owned()));
            }
            return MediaUri::Local(PathBuf::new());
        }

        if let Some(encoded) = strip_prefix_ci(s, "iris-local-windows:") {
            return Self::parse_iris_local_windows(encoded);
        }

        if let Some(path) = Self::local_file_uri_path(s) {
            return Self::from(path);
        }

        Self::from(PathBuf::from(s))
    }

    #[cfg(windows)]
    fn parse_iris_local_windows(encoded: &str) -> Self {
        if let Ok(bytes) = URL_SAFE_NO_PAD.decode(encoded)
            && !bytes.is_empty()
            && bytes.len().is_multiple_of(2)
        {
            use std::os::windows::ffi::OsStringExt;
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect();
            if !units.contains(&0) {
                return Self::from(PathBuf::from(std::ffi::OsString::from_wide(&units)));
            }
        }
        MediaUri::Local(PathBuf::new())
    }

    #[cfg(not(windows))]
    fn parse_iris_local_windows(_encoded: &str) -> Self {
        MediaUri::Local(PathBuf::new())
    }

    /// Converts an unambiguous local file URL. Remote authorities, relative
    /// paths, generated separators and URL options cannot enter this path.
    pub fn local_file_uri_path(s: &str) -> Option<PathBuf> {
        let rest = strip_prefix_ci(s, "file://")?;
        let (authority, path) = rest.split_once('/')?;
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return None;
        }
        if !valid_file_url_tail(path) {
            return None;
        }
        Self::decode_local_file_url(&Url::parse(s).ok()?)
    }

    fn decode_local_file_url(url: &Url) -> Option<PathBuf> {
        if url.host().is_some() || url.path().starts_with("//") {
            return None;
        }
        #[cfg(windows)]
        if !url.path().get(1..).is_some_and(|path| path.contains('/')) {
            return None;
        }
        let path = url.to_file_path().ok()?;
        #[cfg(windows)]
        if !matches!(path.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
            || path.components().any(|component| {
                matches!(component, std::path::Component::Normal(part) if part.to_str().is_some_and(crate::library::windows_verbatim_component))
            })
        {
            return None;
        }
        path.is_absolute().then_some(path)
    }

    /// Direct URLs with userinfo, queries or fragments are session-only. Parameter
    /// names cannot reliably distinguish a resource selector from a bearer token.
    /// A plugin-provided stable identity is independent of its playback URL.
    pub fn may_share_identity(&self) -> bool {
        match self {
            Self::HttpUrl(raw) => parse_http_identity(raw).is_some_and(|url| {
                url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            }),
            Self::Local(path) => !path.as_os_str().is_empty(),
            Self::Archive { archive, entry } => {
                !archive.as_os_str().is_empty()
                    && crate::archive::validate_entry_path(entry).is_ok()
                    && !crate::text::has_control_or_bidi(&archive.to_string_lossy())
            }
            Self::Plugin {
                plugin_id,
                source_id,
                entry_id,
            } => [plugin_id, source_id, entry_id]
                .into_iter()
                .all(|part| !part.is_empty() && !crate::text::has_control_or_bidi(part)),
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, MediaUri::Local(_))
    }

    pub fn is_archive(&self) -> bool {
        matches!(self, MediaUri::Archive { .. })
    }

    pub fn as_local_path(&self) -> Option<&Path> {
        match self {
            MediaUri::Local(p) => Some(p.as_path()),
            _ => None,
        }
    }

    pub fn as_archive(&self) -> Option<(&Path, &str)> {
        match self {
            MediaUri::Archive { archive, entry } => Some((archive.as_path(), entry.as_str())),
            _ => None,
        }
    }

    /// Human-readable display label (basename / last path segment) for recent lists and titles.
    pub fn display_name(&self) -> String {
        match self {
            MediaUri::Local(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.to_string_lossy().into_owned()),
            MediaUri::Archive { archive, entry } => entry
                .rsplit('/')
                .find(|seg| !seg.is_empty() && !crate::text::has_control_or_bidi(seg))
                .map(String::from)
                .or_else(|| {
                    archive
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .filter(|n| !n.is_empty() && !crate::text::has_control_or_bidi(n))
                })
                .unwrap_or_else(|| "Archive item".into()),
            MediaUri::Plugin {
                source_id,
                entry_id,
                ..
            } => entry_id
                .trim_end_matches('/')
                .rsplit('/')
                .find(|seg| !seg.is_empty() && !crate::text::has_control_or_bidi(seg))
                .map(String::from)
                .or_else(|| {
                    (!source_id.is_empty() && !crate::text::has_control_or_bidi(source_id))
                        .then(|| source_id.clone())
                })
                .unwrap_or_else(|| "Plugin stream".into()),
            MediaUri::HttpUrl(u) => {
                let Ok(parsed) = Url::parse(u) else {
                    return "HTTP stream".into();
                };
                if !matches!(parsed.scheme(), "http" | "https") {
                    return "HTTP stream".into();
                }
                parsed
                    .path_segments()
                    .and_then(|mut segs| segs.rfind(|s| !s.is_empty()))
                    .map(|s| percent_decode_str(s).decode_utf8_lossy().into_owned())
                    .filter(|label| {
                        !label.trim().is_empty() && !crate::text::has_control_or_bidi(label)
                    })
                    .or_else(|| {
                        parsed
                            .host()
                            .map(|host| host.to_string())
                            .filter(|host| !crate::text::has_control_or_bidi(host))
                    })
                    .unwrap_or_else(|| "HTTP stream".into())
            }
        }
    }
}

impl From<PathBuf> for MediaUri {
    fn from(path: PathBuf) -> Self {
        MediaUri::Local(crate::library::strip_windows_verbatim_disk(path))
    }
}

impl From<&Path> for MediaUri {
    fn from(path: &Path) -> Self {
        MediaUri::Local(crate::library::strip_windows_verbatim_disk(
            path.to_path_buf(),
        ))
    }
}

impl fmt::Display for MediaUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_uri_string())
    }
}

impl Serialize for MediaUri {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_uri_string())
    }
}

impl<'de> Deserialize<'de> for MediaUri {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(MediaUri::parse(&raw))
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len()
        && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn valid_file_url_tail(path: &str) -> bool {
    if path.starts_with('/')
        || path.ends_with(' ')
        || path
            .bytes()
            .any(|b| b.is_ascii_control() || matches!(b, b'\\' | b'?' | b'#'))
    {
        return false;
    }
    let mut bytes = path.as_bytes();
    while let Some(index) = bytes.iter().position(|&b| b == b'%') {
        let Some(escape) = bytes.get(index + 1..index + 3) else {
            return false;
        };
        if !escape.iter().all(u8::is_ascii_hexdigit)
            || escape.eq_ignore_ascii_case(b"00")
            || escape.eq_ignore_ascii_case(b"2f")
            || (cfg!(windows) && escape.eq_ignore_ascii_case(b"5c"))
        {
            return false;
        }
        bytes = &bytes[index + 3..];
    }
    true
}

fn starts_with_known_scheme(s: &str) -> bool {
    [
        "file://",
        "http://",
        "https://",
        "iris-archive://",
        "iris-plugin://",
        "iris-local:",
        "iris-local-windows:",
    ]
    .iter()
    .any(|p| strip_prefix_ci(s, p).is_some())
}

#[cfg(test)]
mod tests {
    use super::MediaUri;
    use std::path::{Path, PathBuf};

    #[test]
    fn malformed_iris_local_schemes_do_not_fall_back_to_literal_paths() {
        for bad in [
            "iris-local:",
            "iris-local:foo%00bar",
            "iris-local-windows:!!!invalid!!!",
            "iris-local-windows:",
            "iris-local-windows:AAA",
        ] {
            let parsed = MediaUri::parse(bad);
            assert_eq!(parsed, MediaUri::Local(PathBuf::new()), "{bad}");
            assert!(!parsed.may_share_identity(), "{bad}");
            assert_eq!(parsed.to_uri_string(), "", "{bad}");
        }
        #[cfg(windows)]
        {
            let parsed = MediaUri::parse("iris-local:%ff%fe");
            assert_eq!(parsed, MediaUri::Local(PathBuf::new()));
            assert!(!parsed.may_share_identity());
        }
        #[cfg(not(windows))]
        {
            let parsed = MediaUri::parse("iris-local-windows:QQA");
            assert_eq!(parsed, MediaUri::Local(PathBuf::new()));
            assert!(!parsed.may_share_identity());
            assert_eq!(parsed.to_uri_string(), "");
        }
    }

    #[test]
    fn malformed_plugin_uri_components_cannot_be_shared_as_identity() {
        for raw in [
            "iris-plugin:///source/entry",
            "iris-plugin://plugin//entry",
            "iris-plugin://plugin/source/%ff",
            "iris-plugin://plugin/%c0%af/entry",
            "iris-plugin://plugin/source/%00entry",
        ] {
            assert!(
                !MediaUri::parse(raw).may_share_identity(),
                "malformed plugin URI must not enter persistent identity stores: {raw}"
            );
        }
        assert!(MediaUri::parse("iris-plugin://plugin/source/entry").may_share_identity());
        assert!(
            !MediaUri::Plugin {
                plugin_id: "plug\u{202e}in".into(),
                source_id: "source".into(),
                entry_id: "entry".into(),
            }
            .may_share_identity()
        );
        assert_eq!(
            MediaUri::Plugin {
                plugin_id: "plug".into(),
                source_id: "source".into(),
                entry_id: "entry\u{202e}".into(),
            }
            .display_name(),
            "source"
        );
    }

    #[test]
    fn percent_encoded_url_controls_and_bidi_cannot_be_shared_or_displayed() {
        let encoded_bidi = MediaUri::HttpUrl("https://example.com/clip%E2%80%AE.mp4".into());
        assert!(!encoded_bidi.may_share_identity());
        assert_eq!(encoded_bidi.display_name(), "example.com");

        let encoded_control = MediaUri::HttpUrl("https://example.com/clip%0A.mp4".into());
        assert!(!encoded_control.may_share_identity());
        assert_eq!(encoded_control.display_name(), "example.com");

        for malformed in [
            "https://example.com/clip%ZZ.mp4",
            "https://example.com/clip%0.mp4",
        ] {
            let uri = MediaUri::HttpUrl(malformed.into());
            assert!(
                !uri.may_share_identity(),
                "accepted malformed URL: {malformed}"
            );
        }
    }

    #[test]
    fn three_primitives_roundtrip_and_local_emits_file_uri() {
        #[cfg(windows)]
        let abs_path = Path::new(r"C:\Iris Media\测试 #1 %20.mkv");
        #[cfg(not(windows))]
        let abs_path = Path::new("/tmp/Iris Media/测试 #1 %20.mkv");

        let local_abs = MediaUri::from(abs_path);
        let local_str = local_abs.to_uri_string();
        assert!(
            local_str.starts_with("file:///"),
            "expected file:// URI, got {local_str}"
        );
        assert_eq!(local_abs.as_local_path(), Some(abs_path));

        #[cfg(windows)]
        {
            let verbatim = MediaUri::from(PathBuf::from(r"\\?\C:\Iris Media\测试 #1 %20.mkv"));
            assert_eq!(verbatim, local_abs);
            assert_eq!(MediaUri::parse(&verbatim.to_uri_string()), local_abs);
        }

        let cases = [
            local_abs,
            MediaUri::Local(PathBuf::from("/tmp/Iris Media/测试 #1 %20.mkv")),
            MediaUri::Local(PathBuf::from("relative/folder/clip.mp4")),
            MediaUri::HttpUrl("https://cdn.example.com/stream/live.m3u8?k=1".into()),
            MediaUri::Plugin {
                plugin_id: "acme.cloud".into(),
                source_id: "drive-1".into(),
                entry_id: "/folder/sub/item?token=abc&sig=1#part".into(),
            },
        ];

        for uri in cases {
            let encoded = uri.to_uri_string();
            assert_eq!(MediaUri::parse(&encoded), uri);
            let json = serde_json::to_string(&uri).unwrap();
            let from_json: MediaUri = serde_json::from_str(&json).unwrap();
            assert_eq!(from_json, uri);
        }
    }

    #[test]
    fn local_urls_require_an_unambiguous_local_path() {
        for value in [
            "file://server/share/clip.mp4",
            "file:////server/share/clip.mp4",
            "file://localhost//server/share/clip.mp4",
            "file://localhost/%2fserver/share/clip.mp4",
            "file:///clip.mp4?x=1",
            "file:///clip.mp4#t=0",
            "file:///clip%00.mp4",
            "file://u@localhost/clip.mp4",
        ] {
            assert!(MediaUri::local_file_uri_path(value).is_none(), "{value}");
        }
        #[cfg(windows)]
        let value = (
            "file://LOCALHOST/C:/Iris%20Media/clip.mp4",
            r"C:\Iris Media\clip.mp4",
        );
        #[cfg(not(windows))]
        let value = (
            "file://LOCALHOST/tmp/Iris%20Media/clip.mp4",
            "/tmp/Iris Media/clip.mp4",
        );
        assert_eq!(
            MediaUri::local_file_uri_path(value.0).as_deref(),
            Some(Path::new(value.1))
        );
    }

    #[test]
    fn whitespace_and_private_stream_titles_keep_their_identity() {
        for raw in [
            " https://example.com/movie",
            "\u{3000}clip.mp4\u{3000}",
            " clip.mp4 ",
        ] {
            let expected = MediaUri::from(PathBuf::from(raw));
            assert_eq!(MediaUri::parse(raw), expected);
            assert_eq!(MediaUri::parse(&expected.to_uri_string()), expected);
        }
        assert_eq!(
            MediaUri::parse("https://user:secret@example.com/?token=secret#secret").display_name(),
            "example.com"
        );
        assert_eq!(
            MediaUri::parse("https://[invalid]/?token=secret").display_name(),
            "HTTP stream"
        );
        assert_eq!(
            MediaUri::parse("https://example.com/clip%20one.mp4?secret").display_name(),
            "clip one.mp4"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_unc_stays_an_explicit_native_path() {
        let ordinary = MediaUri::from(Path::new(r"\\nas\media\clip.mp4"));
        let verbatim = MediaUri::from(Path::new(r"\\?\UNC\nas\media\clip.mp4"));
        assert_eq!(ordinary, verbatim);
        let encoded = ordinary.to_uri_string();
        assert!(encoded.starts_with("iris-local:"));
        assert_eq!(MediaUri::parse(&encoded), ordinary);
        use std::os::windows::ffi::OsStringExt;
        let opaque = MediaUri::from(PathBuf::from(std::ffi::OsString::from_wide(&[0xd800, 65])));
        assert_eq!(MediaUri::parse(&opaque.to_uri_string()), opaque);
    }

    #[cfg(unix)]
    #[test]
    fn fast_unix_uri_and_with_uri_str_match_reference_url_encoding() {
        for sample in [
            "/",
            "/a",
            "/a/",
            "/Users/alpen/Movies/Season_01/Episode-042.~test.mkv",
            "/Users/alpen/.hidden/file..mkv",
            "/a//b",
            "/a/./b",
            "/a/../b",
            "/a/.",
            "/a/..",
            "/tmp/with space/file.mp4",
            "/tmp/中文/视频.mkv",
            "relative/clip.mp4",
        ] {
            let uri = MediaUri::Local(PathBuf::from(sample));
            let fast = uri.to_uri_string();
            let borrowed = uri.with_uri_str(str::to_owned);
            assert_eq!(fast, borrowed, "with_uri_str mismatch for {sample:?}");
            if let Some(clean) = super::clean_unix_file_uri_path(Path::new(sample)) {
                let ref_url = url::Url::from_file_path(sample).unwrap();
                assert_eq!(format!("file://{clean}"), ref_url.as_str(), "{sample:?}");
                assert_eq!(
                    MediaUri::decode_local_file_url(&ref_url).as_deref(),
                    Some(Path::new(sample))
                );
            }
        }
        // Verify all 128 ASCII chars in plugin URI components match `to_uri_string`.
        for b in 0u8..128 {
            let s = format!("a{}b", b as char);
            let uri = MediaUri::Plugin {
                plugin_id: s.clone(),
                source_id: "src".into(),
                entry_id: s,
            };
            assert_eq!(uri.with_uri_str(str::to_owned), uri.to_uri_string());
        }
    }

    #[test]
    fn archive_uri_roundtrips_and_rejects_malformed_or_traversal_entries() {
        #[cfg(windows)]
        let archive_path = PathBuf::from(r"C:\Iris Media\漫画 #1 %20.cbz");
        #[cfg(not(windows))]
        let archive_path = PathBuf::from("/tmp/Iris Media/漫画 #1 %20.cbz");

        let uri = MediaUri::archive(&archive_path, "ch 1/01 #cover.jpg");
        assert!(uri.is_archive());
        assert!(!uri.is_local());
        assert_eq!(uri.as_local_path(), None);
        assert_eq!(
            uri.as_archive(),
            Some((archive_path.as_path(), "ch 1/01 #cover.jpg"))
        );
        assert_eq!(uri.display_name(), "01 #cover.jpg");
        assert!(uri.may_share_identity());

        let encoded = uri.to_uri_string();
        assert!(encoded.starts_with("iris-archive://"), "{encoded}");
        assert_eq!(MediaUri::parse(&encoded), uri);
        let json = serde_json::to_string(&uri).unwrap();
        assert_eq!(serde_json::from_str::<MediaUri>(&json).unwrap(), uri);

        for bad in [
            "iris-archive://",
            "iris-archive://only-archive",
            "iris-archive://file%3A%2F%2F%2Ftmp%2Fa.zip/..%2Fevil.jpg",
            "iris-archive://file%3A%2F%2F%2Ftmp%2Fa.zip/a/b",
            "iris-archive://file%3A%2F%2F%2Ftmp%2Fa.zip/%ZZ",
            "iris-archive://https%3A%2F%2Fexample.com%2Fa.zip/01.jpg",
            "iris-archive://file%3A%2F%2F%2Ftmp%2Fa.zip/bad%00.jpg",
        ] {
            let parsed = MediaUri::parse(bad);
            assert!(parsed.is_archive(), "{bad}");
            assert!(!parsed.may_share_identity(), "{bad}");
            assert_eq!(parsed.to_uri_string(), "", "{bad}");
        }
    }
}
