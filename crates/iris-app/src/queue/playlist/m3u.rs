//! Offline import/export of local M3U and UTF-8 M3U8 playlists. Input is
//! supplied by an authorized file reader. No entry opens a file or connection.
use super::{MAX_PLAYLIST_ROWS, MediaKey, Playlist, PlaylistError, Track};
use crate::file_intent;
use iris_base::net::http_client::validate_stream_url;
use iris_base::text::{has_disallowed_multiline_char, is_control_or_bidi};
use iris_core::playlist::valid_label;
use std::path::{Component, Path, PathBuf};

pub const MAX_M3U_BYTES: usize = 8 * 1024 * 1024;
const MAX_LINE: usize = 8192;

/// A caller can name a shareable public resource. Never pass a delivery URL,
/// authenticated WebDAV address, handle or temporary cache location.
pub enum PlaylistLocation {
    File(PathBuf),
    PublicHttp(String),
}

pub struct PlaylistImport {
    pub tracks: Vec<Track>,
    pub skipped: usize,
}

pub struct PlaylistExport {
    /// Empty means do not create or replace the destination.
    pub bytes: Vec<u8>,
    pub exported: usize,
    pub skipped: usize,
}

fn directory(path: &Path) -> Result<&Path, PlaylistError> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    if !path.is_absolute()
        || !(extension.eq_ignore_ascii_case("m3u") || extension.eq_ignore_ascii_case("m3u8"))
        || path.components().any(|part| part == Component::ParentDir)
    {
        return Err(PlaylistError::Invalid);
    }
    path.parent().ok_or(PlaylistError::Invalid)
}

fn starts(line: &str, prefix: &str) -> bool {
    line.get(..prefix.len())
        .is_some_and(|text| text.eq_ignore_ascii_case(prefix))
}

fn forbidden(c: char) -> bool {
    is_control_or_bidi(c) || matches!(c, '\u{2028}' | '\u{2029}')
}

fn public_http(line: &str) -> bool {
    (starts(line, "https://") || starts(line, "http://"))
        && line.len() <= MAX_LINE
        && !line.contains(['?', '#', '@', '\\'])
        && !line.chars().any(|c| c.is_whitespace() || forbidden(c))
        && validate_stream_url(line).is_ok()
}

fn local(path: &str, base: &Path) -> Option<PathBuf> {
    if path.is_empty()
        || path.len() > MAX_LINE
        || path.trim() != path
        || path.starts_with(['#', '\\'])
        || path.starts_with("//")
        || path.contains("://")
        || path.chars().any(forbidden)
    {
        return None;
    }
    // A scheme cannot be disguised as a path. Only an absolute Windows disk
    // prefix may use a colon in the first component.
    if let Some((prefix, _)) = path.split_once(':')
        && !prefix.contains(['/', '\\'])
        && !(cfg!(windows) && prefix.len() == 1 && Path::new(path).is_absolute())
    {
        return None;
    }
    let path = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        let relative = path.replace('\\', "/");
        if relative.starts_with('/') {
            return None;
        }
        // Permit a playlist in a subdirectory to name a sibling library.
        // Only ascend from the already chosen base. Traversing an unknown
        // intermediate directory would require resolving possible symlinks.
        let mut parent = base;
        let mut rest = Path::new(&relative);
        while let Ok(suffix) = rest.strip_prefix("..") {
            parent = parent.parent()?;
            rest = suffix;
        }
        if rest.has_root() || matches!(rest.components().next(), Some(Component::Prefix(_))) {
            return None;
        }
        parent.join(rest)
    };
    if !path.is_absolute()
        || !file_intent(&path).can_play()
        || path.components().any(|part| part == Component::ParentDir)
    {
        return None;
    }
    Some(path)
}

fn location(line: &str, base: &Path) -> Option<PlaylistLocation> {
    if public_http(line) {
        return Some(PlaylistLocation::PublicHttp(line.to_owned()));
    }
    local(line, base).map(PlaylistLocation::File)
}

/// Resolve only against a known index or a previously reviewed mapping.
/// Unavailable records may still supply their stable identity. Skipped rows
/// are reported, never silently converted to arbitrary playback commands.
pub fn import_m3u(
    path: &Path,
    bytes: &[u8],
    mut identify: impl FnMut(&PlaylistLocation) -> Option<MediaKey>,
) -> Result<PlaylistImport, PlaylistError> {
    let base = directory(path)?;
    if bytes.len() > MAX_M3U_BYTES {
        return Err(PlaylistError::Limit);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| PlaylistError::Invalid)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if has_disallowed_multiline_char(text) || text.contains(['\u{2028}', '\u{2029}']) {
        return Err(PlaylistError::Invalid);
    }
    let mut entries = Vec::new();
    let mut skipped = 0;
    let mut title = None;
    for raw in text.split(['\r', '\n']) {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if starts(line, "#EXT-X-") {
            return Err(PlaylistError::HlsManifest);
        }
        if starts(line, "# mpv EDL") {
            return Err(PlaylistError::Invalid);
        }
        if line.starts_with('#') {
            if starts(line, "#EXTINF:") {
                title = line
                    .split_once(',')
                    .map(|(_, title)| title.trim())
                    .filter(|title| valid_label(title))
                    .map(str::to_owned);
            }
            continue;
        }
        let label = title.take();
        let Some(item) = location(line, base) else {
            skipped += 1;
            continue;
        };
        if entries.len() == MAX_PLAYLIST_ROWS {
            return Err(PlaylistError::Limit);
        }
        entries.push((item, label));
    }
    // Only after full validation. An HLS tag near the end must not leave a
    // partially imported or partially authorized list.
    let mut tracks = Vec::with_capacity(entries.len());
    for (item, title) in entries {
        if let Some(media) = identify(&item) {
            tracks.push(Track { media, title });
        } else {
            skipped += 1;
        }
    }
    Ok(PlaylistImport { tracks, skipped })
}

fn export_line(item: PlaylistLocation, base: &Path) -> Option<String> {
    match item {
        PlaylistLocation::PublicHttp(address) => public_http(&address).then_some(address),
        PlaylistLocation::File(path) => {
            if !path.is_absolute()
                || path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(".source-playback") || n.starts_with(".iris-"))
            {
                return None;
            }
            let line = if let Some(relative) = path
                .strip_prefix(base)
                .ok()
                .and_then(Path::to_str)
                .filter(|name| !cfg!(unix) || !name.contains('\\'))
            {
                let name = relative.replace('\\', "/");
                if name.starts_with(['#', ' ']) || name.contains(':') {
                    format!("./{name}")
                } else {
                    name
                }
            } else {
                path.to_str()?.to_owned()
            };
            (local(&line, base)? == path).then_some(line)
        }
    }
}

pub fn export_m3u8(
    path: &Path,
    list: &Playlist,
    mut locate: impl FnMut(MediaKey) -> Option<PlaylistLocation>,
) -> Result<PlaylistExport, PlaylistError> {
    let base = directory(path)?;
    let mut output = String::from("#EXTM3U\n");
    let mut exported = 0;
    for row in list.rows() {
        let Some(line) = locate(row.track.media).and_then(|item| export_line(item, base)) else {
            continue;
        };
        if let Some(title) = &row.track.title {
            if title.chars().any(forbidden) {
                return Err(PlaylistError::Invalid);
            }
            output.push_str("#EXTINF:-1,");
            output.push_str(title);
            output.push('\n');
        }
        output.push_str(&line);
        output.push('\n');
        if output.len() > MAX_M3U_BYTES {
            return Err(PlaylistError::Limit);
        }
        exported += 1;
    }
    if exported == 0 {
        output.clear();
    }
    Ok(PlaylistExport {
        bytes: output.into_bytes(),
        exported,
        skipped: list.rows().len() - exported,
    })
}

#[cfg(test)]
mod tests;
