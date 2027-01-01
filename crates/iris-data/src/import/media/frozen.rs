//! Read the subset emitted at a0453e73 (store.rs, store/tsv.rs and media_uri.rs).
//! No lookup, normalization against the current directory, or media I/O.
use std::{collections::HashSet, fmt::Write, path::Path};

fn uri(hex: &str) -> Option<String> {
    if hex.is_empty()
        || hex.len() > 2 * 128 * 1024
        || !hex.len().is_multiple_of(2)
        || !hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    (!text.chars().any(char::is_control)).then_some(text)
}

/// The record writer emits hex URI, favorite, position, duration and an
/// optional 1024-bit watched bitmap. Neither progress nor extensions are
/// imported. Reject ambiguous rows instead of picking a preferred duplicate.
pub(super) fn favorites(bytes: &[u8]) -> Option<Vec<(usize, String)>> {
    let text = std::str::from_utf8(bytes).ok()?;
    if !text.is_empty() && !text.ends_with('\n') {
        return None;
    }
    let mut keys = HashSet::new();
    let mut selected = Vec::new();
    for (line_number, line) in text.lines().enumerate() {
        let mut fields = line.split('\t');
        let key = uri(fields.next()?)?;
        let favorite = match fields.next()? {
            "1" => true,
            "0" => false,
            _ => return None,
        };
        let position = fields.next()?.parse::<f64>().ok()?;
        let duration = fields.next()?.parse::<f64>().ok()?;
        if !position.is_finite() || !duration.is_finite() || position < 0.0 || duration < 0.0 {
            return None;
        }
        if let Some(field) = fields.next() {
            let bits = field.strip_prefix("watched=")?;
            // The frozen reader compared at the writer's three-digit precision.
            if duration == 0.0
                || (duration < 0.001 && format!("{duration:.3}") == "0.000")
                || bits.len() != 256
                || !bits.bytes().all(|b| b.is_ascii_hexdigit())
                || fields.next().is_some()
            {
                return None;
            }
        }
        if favorite {
            selected.push((line_number + 1, key.clone()));
        }
        if !keys.insert(key) || keys.len() > 4096 {
            return None;
        }
    }
    Some(selected)
}

/// Why an entry could not be matched, without retaining its URI or title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnmatchedReason {
    NotIndexed,
    Ambiguous,
    NonLocal,
    Unsupported,
}

// The old writer kept verbatim-only names out of ordinary drive URLs.
#[cfg(any(windows, test))]
fn windows_name(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    !part.is_empty()
        && !part.ends_with([' ', '.'])
        && !part.contains(':')
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
}

#[cfg(any(windows, test))]
fn windows_drive(raw: &str) -> Option<(String, &str)> {
    let raw = if let Some(disk) = raw.strip_prefix(r"\\?\") {
        if raw.encode_utf16().count() >= 248 {
            return None;
        }
        disk
    } else {
        raw
    };
    let [drive, b':', b'\\', ..] = raw.as_bytes() else {
        return None;
    };
    if !drive.is_ascii_alphabetic() || raw.contains('/') {
        return None;
    }
    if !raw[3..].split('\\').all(windows_name) {
        return None;
    }
    Some((
        format!("file:///{}:/", drive.to_ascii_uppercase() as char),
        &raw[3..],
    ))
}

pub(super) fn literal(byte: u8) -> bool {
    byte.is_ascii_graphic() && !b"\"#%<>?^\\`{}".contains(&byte)
}

pub(super) fn ascii_uri_tail(path: &Path) -> Option<&[u8]> {
    let b = path.to_str()?.as_bytes();
    let sep = b
        .iter()
        .rposition(|&c| c == std::path::MAIN_SEPARATOR as u8)?;
    let tail = &b[sep + 1..];
    (!tail.is_empty() && tail != b"." && tail != b".." && tail.iter().all(|&c| literal(c)))
        .then_some(tail)
}

// Diagnose only. Never use the decoded bytes for matching or file access.
// In particular an escaped slash, a lowercase escape or an encoded ASCII
// letter cannot be fixed by asking the user to add another directory.
fn canonical_part(part: &str) -> bool {
    if matches!(part, "" | "." | "..") {
        return false;
    }
    let mut bytes = part.bytes();
    let mut name = Vec::with_capacity(part.len());
    while let Some(byte) = bytes.next() {
        if literal(byte) {
            name.push(byte);
            continue;
        }
        let digit = |byte| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        };
        let (Some(high), Some(low)) = (bytes.next().and_then(digit), bytes.next().and_then(digit))
        else {
            return false;
        };
        let value = high * 16 + low;
        if byte != b'%' || literal(value) || value == b'\\' || value.is_ascii_control() {
            return false;
        }
        name.push(value);
    }
    let Ok(name) = std::str::from_utf8(&name) else {
        return false;
    };
    #[cfg(windows)]
    if !windows_name(name) {
        return false;
    }
    !name.chars().any(char::is_control)
}

pub(super) fn absent(uri: &str) -> UnmatchedReason {
    use UnmatchedReason::{NonLocal, NotIndexed, Unsupported};
    let Some(tail) = uri.strip_prefix("file:///") else {
        return if uri.split_once("://").is_some_and(|(scheme, location)| {
            matches!(scheme, "file" | "http" | "https" | "smb" | "ftp")
                && !location.is_empty()
                && !location.starts_with('/')
        }) {
            NonLocal
        } else {
            Unsupported
        };
    };
    #[cfg(windows)]
    let tail = match tail.as_bytes() {
        [b'A'..=b'Z', b':', b'/', ..] => &tail[3..],
        _ => return Unsupported,
    };
    if tail.split('/').all(canonical_part) {
        NotIndexed
    } else {
        Unsupported
    }
}

/// Encode only known library paths, never decode an old URI into a path.
/// Non-local and noncanonical names deliberately stay unresolved.
pub(super) fn local_uri(path: &Path) -> Option<String> {
    let mut uri = String::with_capacity(128);
    local_uri_into(path, &mut uri).then_some(uri)
}

pub(super) fn local_uri_into(path: &Path, uri: &mut String) -> bool {
    uri.clear();
    let Some(raw) = path.to_str() else {
        return false;
    };
    #[cfg(not(windows))]
    let tail = {
        let Some(t) = raw.strip_prefix('/') else {
            return false;
        };
        uri.push_str("file:///");
        t
    };
    #[cfg(windows)]
    let tail = {
        let Some((prefix, t)) = windows_drive(raw) else {
            return false;
        };
        uri.push_str(&prefix);
        t
    };
    if tail.contains('\0')
        || tail
            .split(std::path::MAIN_SEPARATOR)
            .any(|s| matches!(s, "" | "." | ".."))
    {
        return false;
    }
    for byte in tail.bytes() {
        match byte {
            b if b == std::path::MAIN_SEPARATOR as u8 => uri.push('/'),
            b'\\' => return false,
            _ if literal(byte) => uri.push(char::from(byte)),
            _ => {
                if write!(uri, "%{byte:02X}").is_err() {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unambiguous_windows_drive_names_use_file_urls() {
        assert_eq!(
            windows_drive(r"\\?\c:\a\b"),
            Some(("file:///C:/".into(), r"a\b"))
        );
        for raw in [
            r"\\server\share",
            r"C:\name:alternate",
            r"D:\AUX.txt",
            r"D:\COM².mp4",
            r"\\?\C:\old.\a",
            r"E:\..\x",
            "C:/a/b",
        ] {
            assert!(windows_drive(raw).is_none());
        }
    }

    #[test]
    fn only_a_canonical_local_candidate_can_suggest_adding_a_folder() {
        use UnmatchedReason::{NonLocal, NotIndexed, Unsupported};
        #[cfg(windows)]
        let p = "file:///C:/";
        #[cfg(not(windows))]
        let p = "file:///";
        for part in ["a", "dir/clip%20%231.mp4", "%E7%8C%AB/A%20+%20100%25.mp4"] {
            assert_eq!(absent(&format!("{p}{part}")), NotIndexed);
        }
        for part in [
            "",
            "a/",
            "../x",
            "./x",
            "one//two",
            "clip#1.mp4",
            "x?query",
            "%61",
            "%2F",
            "%5C",
            "%00",
            "%7F",
            "%C2%80",
            "%FF",
            "%E7%8c%AB",
            "has space",
            "a\\b",
            "a%",
        ] {
            assert_eq!(absent(&format!("{p}{part}")), Unsupported, "{part}");
        }
        for r in [
            "https://example.invalid/one",
            "file://server/share",
            "smb://host/path",
        ] {
            assert_eq!(absent(r), NonLocal);
        }
        for o in [
            "not-an-address",
            "file:relative",
            "file:////host/share",
            "http://",
        ] {
            assert_eq!(absent(o), Unsupported);
        }
    }

    #[test]
    fn frozen_local_bytes_and_rows() {
        #[cfg(windows)]
        let (path, prefix) = (r"\\?\C:\猫\A + 100% #.mp4", "file:///C:/");
        #[cfg(not(windows))]
        let (path, prefix) = ("/猫/A + 100% #.mp4", "file:///");
        let uri = format!("{prefix}%E7%8C%AB/A%20+%20100%25%20%23.mp4");
        assert_eq!(absent(&uri), UnmatchedReason::NotIndexed);
        assert_eq!(local_uri(Path::new(path)), Some(uri));
        let row = format!(
            "66696c653a2f2f2f612e6d7034\t1\t42.500\t120.000\twatched={}\n",
            "01".repeat(128)
        );
        assert_eq!(
            favorites(row.as_bytes()).unwrap(),
            [(1, "file:///a.mp4".to_owned())]
        );
        let filtered = format!("66696c653a2f2f2f62\t0\t0\t0\n{row}");
        assert_eq!(
            favorites(filtered.as_bytes()).unwrap(),
            [(2, "file:///a.mp4".to_owned())]
        );
        assert!(favorites(row.repeat(2).as_bytes()).is_none());
        assert!(favorites(row.trim_end().as_bytes()).is_none());
        assert!(favorites(row.replace("watched=", "future=").as_bytes()).is_none());
        assert!(favorites(row.replace("120.000", "0").as_bytes()).is_none());
        assert!(favorites(row.replace("120.000", "0.0004").as_bytes()).is_none());
        assert!(favorites(b"+f\t1\t1.000\t2.000\n").is_none());
        assert!(favorites(b"2+\t1\t1.000\t2.000\n").is_none());
    }
}
