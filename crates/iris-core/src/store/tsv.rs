//! Streaming TSV reader and canonical hex / legacy URI codecs shared by `store` and `recent`.

use std::io::{self, BufRead, Read};
use std::path::Path;

use crate::fs_util;
use crate::media_uri::MediaUri;

use super::recent::MAX_RECENT_TITLE_BYTES;
use super::{MAX_EXTRA_COLUMNS_BYTES, MAX_RECORD_FIELDS, MAX_RECORD_KEY};

const HEX: &[u8; 16] = b"0123456789abcdef";

pub(super) const MAX_LINE: usize = MAX_RECORD_KEY * 2
    + MAX_RECORD_FIELDS
    + MAX_EXTRA_COLUMNS_BYTES
    + MAX_RECENT_TITLE_BYTES * 2
    + 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RowStatus {
    #[default]
    Ok,
    /// Valid row that can be safely canonicalized or privacy-scrubbed on rewrite.
    NeedsRewrite,
    /// Unreadable, malformed, invalid UTF-8, or oversized row: fail closed without rewriting.
    Corrupt,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TsvReadOutcome {
    pub existed: bool,
    pub needs_rewrite: bool,
    pub corrupt: bool,
}

// Stream the old unbounded files while limiting each row's allocation.
pub(super) fn read_tsv(
    path: &Path,
    mut row: impl FnMut(&str) -> RowStatus,
) -> io::Result<TsvReadOutcome> {
    let file = match fs_util::retry_sharing_violation(|| std::fs::File::open(path)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(TsvReadOutcome::default()),
        Err(e) => return Err(e),
    };
    let mut reader = io::BufReader::new(file);
    let mut line = Vec::new();
    let mut outcome = TsvReadOutcome {
        existed: true,
        needs_rewrite: false,
        corrupt: false,
    };
    loop {
        line.clear();
        let n = reader
            .by_ref()
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        if n > MAX_LINE {
            outcome.corrupt = true;
            if !line.ends_with(b"\n") {
                reader.skip_until(b'\n')?;
            }
        } else if let Ok(text) = std::str::from_utf8(&line) {
            match row(text.trim_end_matches(['\r', '\n'])) {
                RowStatus::Ok => {}
                RowStatus::NeedsRewrite => outcome.needs_rewrite = true,
                RowStatus::Corrupt => outcome.corrupt = true,
            }
        } else {
            outcome.corrupt = true;
        }
    }
    Ok(outcome)
}

pub(super) fn canonical_hex_matches(raw: &str, key: &str) -> bool {
    raw.len() == key.len() * 2
        && raw
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .zip(key.bytes())
            .all(|(hex, byte)| *hex == [HEX[(byte >> 4) as usize], HEX[(byte & 15) as usize]])
}

pub(super) fn push_hex(bytes: &[u8], out: &mut String) {
    out.reserve(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(super) fn decode_hex_bytes(hex_text: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let raw = hex_text.as_bytes();
    if raw.is_empty() || !raw.len().is_multiple_of(2) || raw.len() > max_bytes * 2 {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    for &[hi, lo] in raw.as_chunks::<2>().0 {
        out.push((hex_nibble(hi)? << 4) | hex_nibble(lo)?);
    }
    Some(out)
}

/// Decodes a hex-encoded canonical URI, legacy UTF-8 path/WebDAV URI, or legacy OS path.
pub(super) fn decode_any_media_uri(hex_text: &str) -> Option<MediaUri> {
    let bytes = decode_hex_bytes(hex_text, MAX_RECORD_KEY)?;
    if bytes.is_empty() {
        return None;
    }
    if !bytes.contains(&0)
        && let Ok(s) = std::str::from_utf8(&bytes)
        && !s.is_empty()
    {
        #[cfg(windows)]
        if let Some(path) = MediaUri::legacy_unc_file_uri_path(s) {
            return Some(MediaUri::from(path));
        }
        return Some(MediaUri::parse_persisted(s));
    }
    // Legacy Windows paths used UTF-16LE, including in data directories subsequently
    // moved to Unix. Decode textual URIs before treating any bytes as an opaque OS path.
    #[cfg(unix)]
    if !bytes.contains(&0) {
        use std::os::unix::ffi::OsStringExt;
        return Some(MediaUri::Local(std::ffi::OsString::from_vec(bytes).into()));
    }
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect();
    if units.contains(&0) {
        return None;
    }
    if let Ok(text) = String::from_utf16(&units) {
        #[cfg(windows)]
        if let Some(path) = MediaUri::legacy_unc_file_uri_path(&text) {
            return Some(MediaUri::from(path));
        }
        return Some(MediaUri::parse_persisted(&text));
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        Some(MediaUri::Local(
            std::ffi::OsString::from_wide(&units).into(),
        ))
    }
    #[cfg(unix)]
    {
        None
    }
}
