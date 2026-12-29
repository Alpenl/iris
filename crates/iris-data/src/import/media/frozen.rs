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
pub(super) fn favorites(bytes: &[u8]) -> Option<Vec<String>> {
    let text = std::str::from_utf8(bytes).ok()?;
    if !text.is_empty() && !text.ends_with('\n') {
        return None;
    }
    let mut keys = HashSet::new();
    let mut selected = Vec::new();
    for line in text.lines() {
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
            selected.push(key.clone());
        }
        if !keys.insert(key) || keys.len() > 4096 {
            return None;
        }
    }
    Some(selected)
}

// The old writer kept verbatim-only names out of ordinary drive URLs.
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
    for part in raw[3..].split('\\') {
        let stem = part
            .split('.')
            .next()?
            .trim_end_matches(' ')
            .to_ascii_uppercase();
        if part.is_empty()
            || part.ends_with([' ', '.'])
            || part.contains(':')
            || matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|n| {
                    matches!(
                        n,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
        {
            return None;
        }
    }
    Some((
        format!("file:///{}:/", drive.to_ascii_uppercase() as char),
        &raw[3..],
    ))
}

/// Encode only known library paths, never decode an old URI into a path.
/// Non-local and noncanonical names deliberately stay unresolved.
pub(super) fn local_uri(path: &Path) -> Option<String> {
    let raw = path.to_str()?;
    #[cfg(not(windows))]
    let (mut uri, tail) = (String::from("file:///"), raw.strip_prefix('/')?);
    #[cfg(windows)]
    let (mut uri, tail) = windows_drive(raw)?;
    if tail.contains('\0')
        || tail
            .split(std::path::MAIN_SEPARATOR)
            .any(|s| matches!(s, "" | "." | ".."))
    {
        return None;
    }
    for byte in tail.bytes() {
        match byte {
            b if b == std::path::MAIN_SEPARATOR as u8 => uri.push('/'),
            b'\\' => return None,
            b'!'..=b'~' if !b"\"#%<>?^`{}".contains(&byte) => uri.push(char::from(byte)),
            _ => write!(uri, "%{byte:02X}").ok()?,
        }
    }
    Some(uri)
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
    fn frozen_local_bytes_and_rows() {
        #[cfg(windows)]
        let (path, prefix) = (r"\\?\C:\猫\A + 100% #.mp4", "file:///C:/");
        #[cfg(not(windows))]
        let (path, prefix) = ("/猫/A + 100% #.mp4", "file:///");
        let uri = format!("{prefix}%E7%8C%AB/A%20+%20100%25%20%23.mp4");
        assert_eq!(local_uri(Path::new(path)), Some(uri));
        let row = format!(
            "66696c653a2f2f2f612e6d7034\t1\t42.500\t120.000\twatched={}\n",
            "01".repeat(128)
        );
        assert_eq!(favorites(row.as_bytes()).unwrap(), ["file:///a.mp4"]);
        assert!(favorites(row.repeat(2).as_bytes()).is_none());
        assert!(favorites(row.trim_end().as_bytes()).is_none());
        assert!(favorites(row.replace("watched=", "future=").as_bytes()).is_none());
        assert!(favorites(row.replace("120.000", "0").as_bytes()).is_none());
        assert!(favorites(row.replace("120.000", "0.0004").as_bytes()).is_none());
        assert!(favorites(b"+f\t1\t1.000\t2.000\n").is_none());
        assert!(favorites(b"2+\t1\t1.000\t2.000\n").is_none());
    }
}
