//! Safe, pure-Rust `.m3u` / `.m3u8` local playlist parser and serializer.
//!
//! Playlists are ALWAYS parsed in Rust and expanded into validated [`QueueItem`]s.
//! Raw `.m3u`/`.m3u8` paths are NEVER passed to `libmpv` (`access-references=no` remains intact).

use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use iris_base::net::http_client::validate_stream_url;

use crate::catalog::QueueItem;
use crate::export::{self, ExportError};
use crate::fs_util;
use crate::library::{self, Kind};
use crate::media_uri::MediaUri;

/// Hard upper bound on playlist file size (8 MiB).
pub const MAX_PLAYLIST_BYTES: usize = 8 * 1024 * 1024;
/// Hard upper bound on accepted playlist entries.
pub const MAX_PLAYLIST_ENTRIES: usize = 10_000;
const MAX_TITLE_BYTES: usize = 256;
const MAX_ENTRY_LINE_BYTES: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaylistError {
    TooLarge { limit: usize },
    TooManyEntries { limit: usize },
    InvalidUtf8,
    ForbiddenControlOrBidi,
    HlsManifestNotSupported,
    UnsupportedFormat,
    DestinationExists,
    Io(String),
}

impl fmt::Display for PlaylistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { limit } => {
                write!(f, "playlist exceeds maximum size ({} bytes)", limit)
            }
            Self::TooManyEntries { limit } => {
                write!(f, "playlist exceeds maximum entry count ({limit})")
            }
            Self::InvalidUtf8 => f.write_str("playlist file is not valid UTF-8"),
            Self::ForbiddenControlOrBidi => {
                f.write_str("playlist contains forbidden NUL, control, or bidi characters")
            }
            Self::HlsManifestNotSupported => f.write_str(
                "HLS segment/master manifests are not local playlists; open as a stream URL instead",
            ),
            Self::UnsupportedFormat => f.write_str("unsupported playlist format"),
            Self::DestinationExists => f.write_str("auto-suffixed playlist already exists"),
            Self::Io(msg) => write!(f, "playlist I/O error: {msg}"),
        }
    }
}

impl std::error::Error for PlaylistError {}

impl From<io::Error> for PlaylistError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Single validated entry extracted from a local `.m3u` / `.m3u8` playlist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaylistEntry {
    Local {
        path: PathBuf,
        title: Option<String>,
        kind: Kind,
    },
    Remote {
        url: url::Url,
        title: Option<String>,
    },
}

impl PlaylistEntry {
    /// Converts this validated playlist entry into a [`QueueItem`] for `PlayQueue`.
    pub fn into_queue_item(self) -> QueueItem {
        match self {
            Self::Local { path, title, kind } => {
                let uri = MediaUri::from(path);
                let label = title
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| uri.display_name());
                QueueItem::new(uri, label, kind)
            }
            Self::Remote { url, title } => {
                let kind = library::stream_kind(&url);
                let uri = MediaUri::HttpUrl(url.into());
                let label = title
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| uri.display_name());
                QueueItem::new(uri, label, kind)
            }
        }
    }
}

/// Result of parsing a local `.m3u` / `.m3u8` playlist.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedPlaylist {
    pub entries: Vec<PlaylistEntry>,
    pub skipped_count: usize,
}

/// Returns `true` when `path` has a `.m3u` or `.m3u8` extension (case-insensitive).
pub fn is_playlist_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("m3u") || e.eq_ignore_ascii_case("m3u8"))
}

/// Reads and parses a local `.m3u` / `.m3u8` file with strict byte-size bounds.
pub fn parse_local_playlist_file(path: &Path) -> Result<ParsedPlaylist, PlaylistError> {
    let file = fs_util::retry_sharing_violation(|| std::fs::File::open(path))?;
    let mut bytes = Vec::new();
    file.take(MAX_PLAYLIST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_PLAYLIST_BYTES {
        return Err(PlaylistError::TooLarge {
            limit: MAX_PLAYLIST_BYTES,
        });
    }
    let resolved = library::safe_resolve_path(path);
    let base_dir = resolved.parent().unwrap_or_else(|| Path::new("."));
    parse_local_playlist(&bytes, base_dir)
}

/// Parses raw `.m3u` / `.m3u8` bytes against `base_dir`, enforcing all security invariants.
pub fn parse_local_playlist(
    bytes: &[u8],
    base_dir: &Path,
) -> Result<ParsedPlaylist, PlaylistError> {
    if bytes.len() > MAX_PLAYLIST_BYTES {
        return Err(PlaylistError::TooLarge {
            limit: MAX_PLAYLIST_BYTES,
        });
    }
    if bytes.contains(&0) {
        return Err(PlaylistError::ForbiddenControlOrBidi);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| PlaylistError::InvalidUtf8)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.chars().any(is_forbidden_char) {
        return Err(PlaylistError::ForbiddenControlOrBidi);
    }

    let mut entries = Vec::new();
    let mut skipped_count = 0usize;
    let mut pending_title: Option<String> = None;
    let mut saw_first_non_empty = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if !saw_first_non_empty {
            saw_first_non_empty = true;
            if strip_prefix_ci(line, "# mpv EDL").is_some() {
                return Err(PlaylistError::UnsupportedFormat);
            }
        }
        if line.starts_with('#') {
            if is_hls_manifest_tag(line) {
                return Err(PlaylistError::HlsManifestNotSupported);
            }
            if let Some(rest) = strip_prefix_ci(line, "#EXTINF:") {
                pending_title = rest
                    .split_once(',')
                    .and_then(|(_, raw_title)| sanitize_title(raw_title));
            }
            continue;
        }

        let title = pending_title.take();
        if line.len() > MAX_ENTRY_LINE_BYTES {
            skipped_count += 1;
            continue;
        }

        if strip_prefix_ci(line, "http://").is_some() || strip_prefix_ci(line, "https://").is_some()
        {
            match validate_stream_url(line) {
                Ok(parsed) => {
                    if entries.len() >= MAX_PLAYLIST_ENTRIES {
                        return Err(PlaylistError::TooManyEntries {
                            limit: MAX_PLAYLIST_ENTRIES,
                        });
                    }
                    entries.push(PlaylistEntry::Remote { url: parsed, title });
                }
                Err(_) => skipped_count += 1,
            }
            continue;
        }

        let Some((resolved, kind)) = resolve_local_entry(line, base_dir) else {
            skipped_count += 1;
            continue;
        };
        if entries.len() >= MAX_PLAYLIST_ENTRIES {
            return Err(PlaylistError::TooManyEntries {
                limit: MAX_PLAYLIST_ENTRIES,
            });
        }
        entries.push(PlaylistEntry::Local {
            path: resolved,
            title,
            kind,
        });
    }

    Ok(ParsedPlaylist {
        entries,
        skipped_count,
    })
}

/// Write the playlist using the exact path returned by the save dialog.
/// The dialog can only authorize replacement of an existing file at that path.
/// If Iris adds an extension, publish the result without replacing any file.
pub fn write_m3u8_file(items: &[QueueItem], path: &Path) -> Result<usize, PlaylistError> {
    let (content, exported) = serialize_m3u8(items, path.parent())?;
    if exported == 0 {
        return Ok(0);
    }
    let extension = (!is_playlist_path(path)).then_some("m3u8");
    export::write_file(path, content.as_bytes(), extension).map_err(|err| match err {
        ExportError::DestinationExists => PlaylistError::DestinationExists,
        ExportError::Io(err) => err.into(),
    })?;
    Ok(exported)
}

/// Serialize an extended UTF-8 playlist and return the number of entries actually emitted.
/// Session-only streams and their titles never leave the live queue.
/// The destination directory determines which paths can be represented losslessly.
pub fn serialize_m3u8(
    items: &[QueueItem],
    base_dir: Option<&Path>,
) -> Result<(String, usize), PlaylistError> {
    let mut out = String::from("#EXTM3U\n");
    let mut exported = 0;
    for item in items {
        let location = match &item.uri {
            MediaUri::Local(path) => format_local_export_path(path, base_dir),
            MediaUri::HttpUrl(raw) if item.uri.may_share_identity() => validate_stream_url(raw)
                .ok()
                .filter(|url| url.as_str().len() <= MAX_ENTRY_LINE_BYTES)
                .map(String::from),
            _ => None,
        };
        let Some(location) = location else {
            continue;
        };
        if exported == MAX_PLAYLIST_ENTRIES {
            return Err(PlaylistError::TooManyEntries {
                limit: MAX_PLAYLIST_ENTRIES,
            });
        }
        if let Some(title) =
            sanitize_title(&item.title).or_else(|| sanitize_title(&item.uri.display_name()))
        {
            out.push_str("#EXTINF:-1,");
            out.push_str(&title);
            out.push('\n');
        }
        out.push_str(&location);
        out.push('\n');
        if out.len() > MAX_PLAYLIST_BYTES {
            return Err(PlaylistError::TooLarge {
                limit: MAX_PLAYLIST_BYTES,
            });
        }
        exported += 1;
    }
    Ok((out, exported))
}

fn format_local_export_path(path: &Path, base_dir: Option<&Path>) -> Option<String> {
    // A relative queue URI would be reinterpreted against the playlist's directory.
    if !path.is_absolute() {
        return None;
    }
    library::kind_of(path)?;
    let relative = base_dir.and_then(|dir| path.strip_prefix(dir).ok());
    let text = if let Some(rel) = relative {
        let raw = rel.to_str()?;
        // The importer accepts Windows separators in relative entries on Unix.
        // Only an absolute Unix path preserves a literal backslash.
        if cfg!(unix) && raw.contains('\\') {
            path.to_str()?.to_owned()
        } else {
            let mut line = raw.replace('\\', "/");
            if line.starts_with(char::is_whitespace)
                || line.starts_with('#')
                || starts_with_drive_letter_colon(&line)
                || has_rfc3986_scheme_prefix(&line)
            {
                line.insert_str(0, "./");
            }
            line
        }
    } else {
        path.to_str()?.to_owned()
    };
    if text.len() > MAX_ENTRY_LINE_BYTES
        || text.ends_with(char::is_whitespace)
        || text.chars().any(is_forbidden_export_char)
    {
        return None;
    }
    // Directory scans classify symlinks by the link name, but import checks
    // the resolved target's extension. Validate the emitted line as on import
    // and keep the link's spelling in the playlist.
    resolve_local_entry(&text, base_dir.unwrap_or_else(|| Path::new(".")))?;
    Some(text)
}

fn has_unc_prefix(line: &str) -> bool {
    // Only absolute Unix paths treat backslashes literally. Windows and
    // portable relative entries interpret both slash styles as separators.
    if cfg!(unix) && line.starts_with('/') {
        return line.starts_with("//");
    }
    matches!(line.as_bytes(), [b'/' | b'\\', b'/' | b'\\', ..])
}

fn resolve_local_entry(line: &str, base_dir: &Path) -> Option<(PathBuf, Kind)> {
    let path = resolve_local_entry_path(line, base_dir)?;
    let kind = library::kind_of(&path)?;
    Some((path, kind))
}

fn resolve_local_entry_path(line: &str, base_dir: &Path) -> Option<PathBuf> {
    if line.is_empty() || has_unc_prefix(line) || line.contains("://") {
        return None;
    }
    if is_windows_drive_abs(line) {
        #[cfg(windows)]
        {
            return Some(library::safe_resolve_path(Path::new(line)));
        }
        #[cfg(not(windows))]
        {
            return None;
        }
    }
    if starts_with_drive_letter_colon(line) || has_rfc3986_scheme_prefix(line) {
        return None;
    }
    let candidate = Path::new(line);
    if candidate.is_absolute() {
        return Some(library::safe_resolve_path(candidate));
    }
    #[cfg(not(windows))]
    let joined = {
        if line.contains('\\') {
            base_dir.join(line.replace('\\', "/"))
        } else {
            base_dir.join(candidate)
        }
    };
    #[cfg(windows)]
    let joined = base_dir.join(candidate);
    Some(library::safe_resolve_path(&joined))
}

fn is_hls_manifest_tag(line: &str) -> bool {
    const TAGS: &[&str] = &[
        "#EXT-X-TARGETDURATION",
        "#EXT-X-STREAM-INF",
        "#EXT-X-I-FRAME-STREAM-INF",
    ];
    TAGS.iter().any(|tag| {
        strip_prefix_ci(line, tag).is_some_and(|rest| {
            rest.is_empty() || rest.starts_with(':') || rest.starts_with(char::is_whitespace)
        })
    })
}

fn is_windows_drive_abs(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

fn starts_with_drive_letter_colon(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn has_rfc3986_scheme_prefix(s: &str) -> bool {
    let Some((prefix, _)) = s.split_once(':') else {
        return false;
    };
    if prefix.len() < 2 || prefix.contains('/') || prefix.contains('\\') {
        return false;
    }
    let b = prefix.as_bytes();
    b[0].is_ascii_alphabetic()
        && b[1..]
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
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

fn is_forbidden_char(ch: char) -> bool {
    crate::text::is_disallowed_multiline_char(ch)
}

pub(crate) fn is_forbidden_export_char(ch: char) -> bool {
    crate::text::is_control_or_bidi(ch)
}

pub(crate) fn sanitize_single_line_title(raw: &str, max_bytes: usize) -> Option<String> {
    let bytes = raw.as_bytes();
    if !bytes.is_empty()
        && bytes.len() <= max_bytes
        && bytes[0] != b' '
        && *bytes.last().unwrap() != b' '
    {
        let mut prev_space = false;
        let mut clean_ascii = true;
        for &b in bytes {
            if !(0x20..0x7f).contains(&b) || (b == b' ' && prev_space) {
                clean_ascii = false;
                break;
            }
            prev_space = b == b' ';
        }
        if clean_ascii {
            return Some(raw.to_owned());
        }
    }
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    let mut pending_space = false;
    for ch in raw.chars() {
        if is_forbidden_export_char(ch) {
            if matches!(ch, '\t' | '\n' | '\r') && !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        let extra = usize::from(pending_space) + ch.len_utf8();
        if out.len() + extra > max_bytes {
            break;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    (!out.is_empty()).then_some(out)
}

fn sanitize_title(raw: &str) -> Option<String> {
    sanitize_single_line_title(raw, MAX_TITLE_BYTES)
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_PLAYLIST_BYTES, MAX_PLAYLIST_ENTRIES, ParsedPlaylist, PlaylistEntry, PlaylistError,
        is_playlist_path, parse_local_playlist, parse_local_playlist_file, serialize_m3u8,
    };
    use crate::catalog::QueueItem;
    use crate::library::Kind;
    use crate::media_uri::MediaUri;
    use crate::test_util::TestDir;
    use std::path::{Path, PathBuf};

    #[test]
    fn parses_bom_extinf_relative_posix_and_windows_separators() {
        let dir = TestDir::new("playlist-basic");
        let sub = dir.join("Season 1");
        std::fs::create_dir_all(&sub).unwrap();
        let ep1 = sub.join("ep01.mkv");
        let ost = dir.join("theme.flac");
        std::fs::write(&ep1, b"v").unwrap();
        std::fs::write(&ost, b"a").unwrap();

        let content = concat!(
            "\u{feff}#EXTM3U\r\n",
            "#EXTINF:1420,Opening Episode\r\n",
            "Season 1\\ep01.mkv\r\n",
            "#EXTINF:-1,  Theme   Song  \r\n",
            "./theme.flac\r\n",
            "#EXTINF:30,Remote Stream\r\n",
            "https://cdn.example.com/live/ch1.m3u8\r\n",
            "#EXTINF:0,Audio URL\r\n",
            "https://cdn.example.com/tracks/demo.mp3\r\n",
        );
        let parsed = parse_local_playlist(content.as_bytes(), dir.path()).unwrap();
        assert_eq!(parsed.skipped_count, 0);
        assert_eq!(parsed.entries.len(), 4);

        let expected_ep1 = crate::library::safe_resolve_path(&ep1);
        let expected_ost = crate::library::safe_resolve_path(&ost);
        assert_eq!(
            parsed.entries[0],
            PlaylistEntry::Local {
                path: expected_ep1,
                title: Some("Opening Episode".into()),
                kind: Kind::Video,
            }
        );
        assert_eq!(
            parsed.entries[1],
            PlaylistEntry::Local {
                path: expected_ost,
                title: Some("Theme Song".into()),
                kind: Kind::Audio,
            }
        );
        assert_eq!(
            parsed.entries[2],
            PlaylistEntry::Remote {
                url: "https://cdn.example.com/live/ch1.m3u8".parse().unwrap(),
                title: Some("Remote Stream".into()),
            }
        );

        let q_audio = parsed.entries[3].clone().into_queue_item();
        assert_eq!(q_audio.kind, Kind::Audio);
        assert_eq!(q_audio.title, "Audio URL");
    }

    #[test]
    fn rejects_adversarial_schemes_unc_ssrf_and_non_media_extensions() {
        let dir = TestDir::new("playlist-adversarial");
        let good = dir.join("clip.mp4");
        std::fs::write(&good, b"v").unwrap();

        let body = [
            "#EXTM3U",
            "edl://%10%secret.mp4",
            "EDL://other.mkv",
            "edl:inline.mp4",
            "mpv://internal/cmd.mp4",
            "lavfi://testsrc=duration=5.mp4",
            "memory://payload.mp4",
            "data://text/plain;base64,AAAA",
            "data:video/mp4;base64,AAAA",
            "file:///etc/passwd",
            "file:///tmp/clip.mp4",
            "ftp://files.example.com/a.mp4",
            "smb://nas/share/a.mp4",
            "iris-plugin://iris.webdav/nas/a.mp4",
            "iris-local:%2Ftmp%2Fa.mp4",
            r"\\evil.example\share\leak.mp4",
            r"\\?\C:\Windows\win.mp4",
            r"\\.\PhysicalDrive0.mp4",
            "//evil.example/share/leak.mp4",
            "C:drive-relative.mp4",
            "http://169.254.169.254/latest/meta-data.mp4",
            "http://127.0.0.1:80/admin.mp4",
            "http://localhost:22/ssh.mp4",
            "http://0.0.0.0:8080/a.mp4",
            "nested.m3u8",
            "notes.txt",
            "subtitle.srt",
            "clip.mp4",
        ]
        .join("\n");

        let parsed = parse_local_playlist(body.as_bytes(), dir.path()).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.skipped_count, 26);
        assert_eq!(
            parsed.entries[0],
            PlaylistEntry::Local {
                path: crate::library::safe_resolve_path(&good),
                title: None,
                kind: Kind::Video,
            }
        );
    }

    #[test]
    fn mixed_unc_prefixes_are_rejected_except_for_literal_unix_backslashes() {
        let base = Path::new(".");
        let paths = [r"\/nas/share/a.mp4", r"/\nas/share/b.mp4"];
        let parsed = parse_local_playlist(paths.join("\n").as_bytes(), base).unwrap();
        let items =
            paths.map(|path| QueueItem::new(MediaUri::Local(path.into()), "Clip", Kind::Video));
        let (text, exported) = serialize_m3u8(&items, None).unwrap();
        let expected = usize::from(cfg!(unix));
        assert_eq!(parsed.skipped_count, paths.len() - expected);
        assert_eq!(exported, expected);
        let reloaded = parse_local_playlist(text.as_bytes(), base).unwrap();
        assert_eq!(reloaded.skipped_count, 0);
        assert_eq!(reloaded.entries.len(), expected);
        #[cfg(unix)]
        {
            assert_eq!(
                parsed.entries[0].clone().into_queue_item().uri,
                items[1].uri
            );
            assert_eq!(reloaded.entries[0].clone().into_queue_item(), items[1]);
        }
    }

    #[test]
    fn rejects_hls_manifests_control_bidi_oversize_and_entry_cap() {
        let base = Path::new("/tmp");

        let hls_media = b"#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\nseg0.ts\n";
        assert_eq!(
            parse_local_playlist(hls_media, base),
            Err(PlaylistError::HlsManifestNotSupported)
        );

        let hls_master =
            b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1280000\nhttps://cdn.example.com/low.m3u8\n";
        assert_eq!(
            parse_local_playlist(hls_master, base),
            Err(PlaylistError::HlsManifestNotSupported)
        );

        let mpv_edl = b"# mpv EDL v0\nclip.mp4\n";
        assert_eq!(
            parse_local_playlist(mpv_edl, base),
            Err(PlaylistError::UnsupportedFormat)
        );

        assert_eq!(
            parse_local_playlist(b"#EXTM3U\nclip\0.mp4\n", base),
            Err(PlaylistError::ForbiddenControlOrBidi)
        );
        assert_eq!(
            parse_local_playlist("#EXTM3U\nclip\u{202E}4pm.mkv\n".as_bytes(), base),
            Err(PlaylistError::ForbiddenControlOrBidi)
        );
        assert_eq!(
            parse_local_playlist(b"#EXTM3U\n\x07bell.mp4\n", base),
            Err(PlaylistError::ForbiddenControlOrBidi)
        );
        assert_eq!(
            parse_local_playlist(&[0xff, 0xfe, 0xfd], base),
            Err(PlaylistError::InvalidUtf8)
        );

        let oversized = vec![b'a'; MAX_PLAYLIST_BYTES + 1];
        assert_eq!(
            parse_local_playlist(&oversized, base),
            Err(PlaylistError::TooLarge {
                limit: MAX_PLAYLIST_BYTES
            })
        );

        let mut too_many = String::from("#EXTM3U\n");
        for i in 0..=MAX_PLAYLIST_ENTRIES {
            too_many.push_str(&format!("clip_{i}.mp4\n"));
        }
        assert_eq!(
            parse_local_playlist(too_many.as_bytes(), base),
            Err(PlaylistError::TooManyEntries {
                limit: MAX_PLAYLIST_ENTRIES
            })
        );
    }

    #[test]
    fn large_queue_can_be_exported_and_imported_again() {
        let entries: Vec<_> = (0..2001)
            .map(|i| {
                QueueItem::new(
                    MediaUri::HttpUrl(format!("https://example.org/{i}.mp4")),
                    format!("Clip {i}"),
                    Kind::Video,
                )
            })
            .collect();
        let (playlist, exported) = serialize_m3u8(&entries, None).unwrap();
        assert_eq!(exported, entries.len());
        let parsed = parse_local_playlist(playlist.as_bytes(), Path::new(".")).unwrap();
        assert_eq!(parsed.skipped_count, 0);
        assert_eq!(parsed.entries.len(), entries.len());
        assert_eq!(
            parsed.entries.last().cloned().unwrap().into_queue_item(),
            entries[2000]
        );
    }

    #[test]
    fn serialize_m3u8_roundtrips_and_sanitizes_titles_and_special_filenames() {
        let dir = TestDir::new("playlist-roundtrip");
        let hash_clip = dir.join("#01_intro.mp4");
        let sub_dir = dir.join("Disk 1");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let nested = sub_dir.join("track.flac");
        std::fs::write(&hash_clip, b"v").unwrap();
        std::fs::write(&nested, b"a").unwrap();

        let base = crate::library::safe_resolve_path(dir.path());
        let hash_clip_abs = crate::library::safe_resolve_path(&hash_clip);
        let nested_abs = crate::library::safe_resolve_path(&nested);

        let items = vec![
            QueueItem::new(
                MediaUri::Local(hash_clip_abs.clone()),
                "Intro\r\n#EXT-X-TARGETDURATION:10",
                Kind::Video,
            ),
            QueueItem::new(MediaUri::Local(nested_abs.clone()), "Track 1", Kind::Audio),
            QueueItem::new(
                MediaUri::HttpUrl("https://media.example.com/live/stream.m3u8".into()),
                "Live Channel",
                Kind::Video,
            ),
            QueueItem::new(
                MediaUri::Plugin {
                    plugin_id: "iris.webdav".into(),
                    source_id: "nas".into(),
                    entry_id: "/secret.mkv".into(),
                },
                "NAS Movie",
                Kind::Video,
            ),
        ];

        let (m3u8, exported) = serialize_m3u8(&items, Some(&base)).unwrap();
        assert_eq!(exported, 3);
        assert!(m3u8.starts_with("#EXTM3U\n"));
        assert!(m3u8.contains("./#01_intro.mp4\n"));
        assert!(m3u8.contains("Disk 1/track.flac\n"));
        assert!(!m3u8.contains("iris-plugin://"));
        assert!(!m3u8.contains("\n#EXT-X-TARGETDURATION"));

        let playlist_file = base.join("mix.m3u8");
        assert!(is_playlist_path(&playlist_file));
        assert!(is_playlist_path(Path::new("old.M3U")));
        assert!(!is_playlist_path(Path::new("movie.mp4")));

        std::fs::write(&playlist_file, &m3u8).unwrap();
        let ParsedPlaylist {
            entries,
            skipped_count,
        } = parse_local_playlist_file(&playlist_file).unwrap();
        assert_eq!(skipped_count, 0);
        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries[0],
            PlaylistEntry::Local {
                path: hash_clip_abs,
                title: Some("Intro #EXT-X-TARGETDURATION:10".into()),
                kind: Kind::Video,
            }
        );
        assert_eq!(
            entries[1],
            PlaylistEntry::Local {
                path: nested_abs,
                title: Some("Track 1".into()),
                kind: Kind::Audio,
            }
        );
        assert_eq!(
            entries[2],
            PlaylistEntry::Remote {
                url: "https://media.example.com/live/stream.m3u8"
                    .parse()
                    .unwrap(),
                title: Some("Live Channel".into()),
            }
        );
    }

    #[test]
    fn m3u8_preserves_ambiguous_relative_names_and_counts_only_readable_entries() {
        let dir = TestDir::new("playlist-ambiguous");
        let base = crate::library::safe_resolve_path(dir.path());
        let names = [
            " movie.mp4",
            "movie.mp4",
            " #a.mp4",
            #[cfg(unix)]
            "x:a.mp4",
            #[cfg(unix)]
            r"a\b.mp4",
        ];
        let mut items = Vec::new();
        for name in names {
            let path = base.join(name);
            std::fs::write(&path, b"v").unwrap();
            items.push(QueueItem::new(MediaUri::Local(path), name, Kind::Video));
        }
        items.push(QueueItem::new(
            MediaUri::Local(base.join("bad.txt")),
            "bad",
            Kind::Video,
        ));
        items.push(QueueItem::new(
            MediaUri::HttpUrl(format!(
                "https://example.org/{}",
                "a".repeat(super::MAX_ENTRY_LINE_BYTES)
            )),
            "long",
            Kind::Video,
        ));
        let (text, count) = serialize_m3u8(&items, Some(&base)).unwrap();
        assert_eq!(count, names.len());
        let parsed = parse_local_playlist(text.as_bytes(), &base).unwrap();
        assert_eq!(parsed.skipped_count, 0);
        assert_eq!(parsed.entries.len(), count);
        for (entry, item) in parsed.entries.into_iter().zip(items) {
            assert_eq!(entry.into_queue_item().uri, item.uri);
        }
    }

    #[cfg(unix)]
    #[test]
    fn export_checks_symlink_targets_without_rewriting_links_or_skipping_offline_files() {
        use std::os::unix::fs::symlink;

        let dir = TestDir::new("playlist-symlink");
        let base = crate::library::safe_resolve_path(dir.path());
        std::fs::write(base.join("data.bin"), b"data").unwrap();
        symlink("data.bin", base.join("alias.mp4")).unwrap();
        let entries = crate::library::scan_local_or_share(&base).entries;
        assert_eq!(entries.len(), 1);
        let alias = QueueItem::from_local_entry(&entries[0]);
        let dest = base.join("mix.m3u8");
        std::fs::write(&dest, b"keep").unwrap();
        assert_eq!(super::write_m3u8_file(&[alias], &dest).unwrap(), 0);
        assert_eq!(std::fs::read(&dest).unwrap(), b"keep");

        std::fs::write(base.join("video.mkv"), b"video").unwrap();
        symlink("video.mkv", base.join("link.mp4")).unwrap();
        let items = ["link.mp4", "offline.mp4"]
            .map(|name| QueueItem::new(MediaUri::Local(base.join(name)), name, Kind::Video));
        assert_eq!(super::write_m3u8_file(&items, &dest).unwrap(), 2);
        let text = std::fs::read_to_string(&dest).unwrap();
        assert!(text.contains("\nlink.mp4\n"));
        assert!(text.contains("\noffline.mp4\n"));
        let parsed = parse_local_playlist_file(&dest).unwrap();
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.skipped_count, 0);
    }

    #[test]
    fn relative_parent_traversal_normalizes_cleanly() {
        let dir = TestDir::new("playlist-parent");
        let lists = dir.join("lists");
        let media = dir.join("media");
        std::fs::create_dir_all(&lists).unwrap();
        std::fs::create_dir_all(&media).unwrap();
        let clip = media.join("scene.mp4");
        std::fs::write(&clip, b"v").unwrap();

        let parsed = parse_local_playlist(b"../media/scene.mp4\n", &lists).unwrap();
        assert_eq!(parsed.skipped_count, 0);
        assert_eq!(
            parsed.entries,
            vec![PlaylistEntry::Local {
                path: crate::library::safe_resolve_path(&clip),
                title: None,
                kind: Kind::Video,
            }]
        );
    }

    #[test]
    fn windows_drive_paths_behave_safely_per_platform() {
        let parsed = parse_local_playlist(b"C:\\Videos\\clip.mp4\n", Path::new("/tmp")).unwrap();
        #[cfg(windows)]
        {
            assert_eq!(parsed.skipped_count, 0);
            assert_eq!(parsed.entries.len(), 1);
            assert!(matches!(
                &parsed.entries[0],
                PlaylistEntry::Local { path, kind: Kind::Video, .. }
                    if path == &PathBuf::from(r"C:\Videos\clip.mp4")
            ));
        }
        #[cfg(not(windows))]
        {
            assert!(parsed.entries.is_empty());
            assert_eq!(parsed.skipped_count, 1);
            let _ = PathBuf::new();
        }
    }
}
