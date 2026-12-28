//! Streaming TSV reader and canonical hex URI codecs shared by `store` and `recent`.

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
    pub original: Option<fs_util::FileStamp>,
    pub needs_rewrite: bool,
    pub corrupt: bool,
}

// Stream TSV files while bounding each row's allocation.
pub(super) fn read_tsv(
    path: &Path,
    row: impl FnMut(&str) -> RowStatus,
) -> io::Result<TsvReadOutcome> {
    let Some((file, original)) = fs_util::open_stamped_file(path)? else {
        return Ok(TsvReadOutcome::default());
    };
    let mut outcome = read_tsv_reader(file, row)?;
    outcome.original = Some(original);
    Ok(outcome)
}

pub(super) fn read_tsv_reader<R: Read>(
    source: R,
    mut row: impl FnMut(&str) -> RowStatus,
) -> io::Result<TsvReadOutcome> {
    let mut reader = io::BufReader::new(source);
    let mut line = Vec::new();
    let mut outcome = TsvReadOutcome::default();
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
            // Consume one line ending only. A second CR is part of the row,
            // not permission to strip control bytes from an opaque column.
            let text = text
                .strip_suffix("\r\n")
                .or_else(|| text.strip_suffix('\n'))
                .unwrap_or(text);
            match row(text) {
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

pub(super) fn push_hex(bytes: &[u8], out: &mut String) {
    out.reserve(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
}

// The low four bits are the nibble. Bit 4 records uppercase spelling;
// 0xff poisons the entire row, even in a fixed-size coverage bitmap.
const UPPER: u8 = 0x10;
const NIBBLES: [u8; 256] = {
    let mut digits = [0xff; 256];
    let mut i = 0;
    while i < HEX.len() {
        digits[HEX[i] as usize] = i as u8;
        if i >= 10 {
            digits[HEX[i].to_ascii_uppercase() as usize] = i as u8 | UPPER;
        }
        i += 1;
    }
    digits
};

/// Returns whether the source needs a lowercase rewrite.
pub(super) fn decode_hex_into(raw: &str, out: &mut [u8]) -> Option<bool> {
    if raw.len() != out.len() * 2 {
        return None;
    }
    let mut seen = 0;
    for (byte, &[hi, lo]) in out.iter_mut().zip(raw.as_bytes().as_chunks::<2>().0) {
        let hi = NIBBLES[hi as usize];
        let lo = NIBBLES[lo as usize];
        seen |= hi | lo;
        *byte = (hi << 4) | (lo & 15);
    }
    (seen != 0xff).then_some(seen & UPPER != 0)
}

pub(super) fn decode_hex_bytes(raw: &str, max_bytes: usize) -> Option<(Vec<u8>, bool)> {
    if raw.is_empty() || raw.len() > max_bytes * 2 {
        return None;
    }
    let mut out = vec![0; raw.len() / 2];
    let rewrite = decode_hex_into(raw, &mut out)?;
    (!out.contains(&0)).then_some((out, rewrite))
}

/// Decode and validate the URI for both TSV formats. Keep the original
/// allocation when it already holds the canonical record key.
pub(super) fn decode_media_key(raw: &str) -> Option<(MediaUri, String, bool)> {
    let (bytes, mut rewrite) = decode_hex_bytes(raw, MAX_RECORD_KEY)?;
    let (uri, source) = match String::from_utf8(bytes) {
        Ok(text) => (MediaUri::parse(&text), Some(text)),
        #[cfg(unix)]
        Err(err) => {
            use std::os::unix::ffi::OsStringExt;
            let path = std::ffi::OsString::from_vec(err.into_bytes()).into();
            (MediaUri::Local(path), None)
        }
        #[cfg(not(unix))]
        Err(_) => return None,
    };
    let key = uri.with_uri_str(|key| match source {
        Some(raw) if raw == key => raw,
        _ => {
            rewrite = true;
            key.to_owned()
        }
    });
    if key.is_empty() || key.len() > MAX_RECORD_KEY || uri.has_forbidden_non_local_char() {
        return None;
    }
    Some((uri, key, rewrite))
}
