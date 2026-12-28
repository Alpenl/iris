//! Repairs local SSA/ASS copies without changing the source. FFmpeg needs
//! [Script Info] at the start and case-sensitive Dialogue: records. Otherwise
//! mpv can reject the track or select it without showing any text.

use std::collections::HashMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use tempfile::TempDir;

const MAX_REPAIRABLE_SUBTITLE_BYTES: usize = 16 * 1024 * 1024;
const SCRIPT_INFO_LINE: &[u8] = b"[Script Info]\r\n";
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// Per-session private directory holding repaired subtitle copies handed to mpv.
#[derive(Default)]
pub(in crate::player) struct SubtitleRepairStaging {
    dir: Option<TempDir>,
    staged: HashMap<(PathBuf, [u8; 32]), PathBuf>,
}

impl SubtitleRepairStaging {
    /// Return the private copy for mpv, or None to use the original file.
    pub(in crate::player) fn prepare(&mut self, path: &Path) -> Option<PathBuf> {
        // A subtitle can be edited and reopened at the same path in this session.
        // Keep earlier generations immutable while mpv still references them.
        let repaired = repaired_subtitle(path)?;
        let digest = ring::digest::digest(&ring::digest::SHA256, &repaired);
        let key = (path.to_owned(), digest.as_ref().try_into().ok()?);
        if let Some(staged) = self.staged.get(&key) {
            return Some(staged.clone());
        }
        let index = self.staged.len();
        let staged_name = staged_file_name(index, path)?;
        let destination = self.staging_dir()?.path().join(staged_name);
        destination.to_str()?;
        fs::write(&destination, repaired).ok()?;
        self.staged.insert(key, destination.clone());
        Some(destination)
    }

    fn staging_dir(&mut self) -> Option<&TempDir> {
        if self.dir.is_none() {
            let dir = tempfile::Builder::new()
                .prefix("iris-subtitle-repair-")
                .tempdir()
                .ok()?;
            self.dir = Some(dir);
        }
        self.dir.as_ref()
    }
}

fn repaired_subtitle(path: &Path) -> Option<Vec<u8>> {
    if !matches!(
        crate::library::safe_subtitle_extension(path),
        Some("ass" | "ssa")
    ) {
        return None;
    }
    let file = File::open(path).ok()?;
    let bytes = crate::fs_util::read_file_bounded(&file, MAX_REPAIRABLE_SUBTITLE_BYTES).ok()?;
    normalize_subtitle(bytes)
}

fn staged_file_name(index: usize, path: &Path) -> Option<String> {
    let ext = crate::library::safe_subtitle_extension(path)?;
    let raw_name = path.file_name()?.to_str()?;
    if raw_name.len() <= 120 {
        return Some(format!("{index:03}-{raw_name}"));
    }
    let stem = path.file_stem()?.to_str()?;
    let truncated = &stem[..stem.floor_char_boundary(96)];
    Some(format!("{index:03}-{truncated}.{ext}"))
}

fn normalize_subtitle(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    // Only UTF-16 needs decoding before finding the ASCII syntax. Keep mpv's
    // choice of charset for every file that needs no structural repair.
    if bytes.starts_with(b"\xFF\xFE") || bytes.starts_with(b"\xFE\xFF") {
        bytes = crate::lyrics::decode_text_bytes(&bytes)?.into_bytes();
    }
    let mut changed = false;
    let start = if bytes.starts_with(UTF8_BOM) {
        UTF8_BOM.len()
    } else {
        0
    };
    let body = &mut bytes[start..];
    let header = SCRIPT_INFO_LINE.trim_ascii_end();
    let missing = !body.starts_with(header);
    let mut events = false;
    let mut dialogue = false;
    for line in body.split_mut(|b| matches!(b, b'\n' | b'\r')) {
        if line.is_empty() {
            continue;
        }
        if line.starts_with(b"Dialogue:") {
            dialogue |= events;
            continue;
        }
        let len = match std::str::from_utf8(line) {
            Ok(text) => text.trim_start().len(),
            Err(_) => line.trim_ascii_start().len(),
        };
        let (indent, line) = line.split_at_mut(line.len() - len);
        if line.starts_with(b"[") {
            let section = line.trim_ascii_end();
            events = section.eq_ignore_ascii_case(b"[Events]");
            if missing && section.eq_ignore_ascii_case(header) {
                line[..header.len()].fill(b' ');
            }
        } else if events
            && let Some(tag) = line.get_mut(..9)
            && tag.eq_ignore_ascii_case(b"Dialogue:")
        {
            dialogue = true;
            if tag != b"Dialogue:" {
                tag.copy_from_slice(b"Dialogue:");
                changed = true;
            }
        } else {
            continue;
        }
        if !indent.is_ascii() {
            indent.fill(b' ');
            changed = true;
        }
    }
    if !dialogue || !(missing || changed) || bytes.contains(&0) {
        return None;
    }
    if missing {
        bytes.splice(start..start, SCRIPT_INFO_LINE.iter().copied());
    }
    if std::str::from_utf8(&bytes).is_err() {
        // The ASCII format and style lines skew character set detection.
        let first = bytes.iter().position(|b| !b.is_ascii())?;
        let text = crate::lyrics::decode_text_bytes(&bytes[first..])?;
        bytes.truncate(first);
        bytes.extend_from_slice(text.as_bytes());
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestDir;

    fn legacy_ass_body() -> Vec<u8> {
        [
            "[V4+ Styles]\r\n",
            "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\r\n",
            "Style: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\r\n",
            "\r\n",
            "[Events]\r\n",
            "Format: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\n",
            "Dialogue: Marked=0,0:00:00.00,0:00:03.00,Default,,0000,0000,0000,,旧字幕\r\n",
        ]
        .concat()
        .into_bytes()
    }

    #[test]
    fn missing_script_info_is_staged_after_bom_without_touching_the_source() {
        let dir = TestDir::new("subtitle-repair-stages");
        let source = dir.join("legacy.ass");
        let original = [UTF8_BOM, legacy_ass_body().as_slice()].concat();
        fs::write(&source, &original).unwrap();

        let mut staging = SubtitleRepairStaging::default();
        let staged = staging
            .prepare(&source)
            .expect("legacy ASS should be staged");
        let repaired = fs::read(&staged).unwrap();
        assert_eq!(
            &repaired[..UTF8_BOM.len() + SCRIPT_INFO_LINE.len()],
            [UTF8_BOM, SCRIPT_INFO_LINE].concat()
        );
        assert_eq!(
            &repaired[UTF8_BOM.len() + SCRIPT_INFO_LINE.len()..],
            legacy_ass_body()
        );
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(staging.prepare(&source).as_deref(), Some(staged.as_path()));
        assert_eq!(
            staged.file_name().and_then(|name| name.to_str()),
            Some("000-legacy.ass")
        );
    }

    #[test]
    fn reopening_an_edited_file_does_not_reuse_stale_text() {
        let dir = TestDir::new("subtitle-repair-edit");
        let source = dir.join("episode.ssa");
        let mut staging = SubtitleRepairStaging::default();
        fs::write(&source, "[Events]\nDialogue: old").unwrap();
        let first = staging.prepare(&source).unwrap();
        fs::write(&source, "[Events]\nDialogue: new").unwrap();
        let next = staging.prepare(&source).unwrap();
        assert!(fs::read_to_string(first).unwrap().ends_with("old"));
        assert!(fs::read_to_string(next).unwrap().ends_with("new"));
        fs::write(&source, "[Script Info]\n[Events]\nDialogue: new").unwrap();
        assert!(staging.prepare(&source).is_none());
    }

    #[test]
    fn valid_or_unrelated_files_are_not_staged() {
        let dir = TestDir::new("subtitle-repair-skips");
        let valid = dir.join("valid.ass");
        fs::write(
            &valid,
            format!(
                "[Script Info]\r\n{}",
                String::from_utf8(legacy_ass_body()).unwrap()
            ),
        )
        .unwrap();
        let text = dir.join("notes.ass");
        fs::write(&text, "not a subtitle\r\n").unwrap();
        let srt = dir.join("legacy.srt");
        fs::write(&srt, String::from_utf8(legacy_ass_body()).unwrap()).unwrap();

        let mut staging = SubtitleRepairStaging::default();
        assert_eq!(staging.prepare(&valid), None);
        for (encoding, text) in [
            (
                encoding_rs::WINDOWS_1252,
                "Fermez la fenêtre, s’il vous plaît.",
            ),
            (encoding_rs::WINDOWS_1250, "Dziękuję za uwagę!"),
            (encoding_rs::GBK, "字幕测试"),
        ] {
            let body = format!("[Script Info]\r\n[Events]\r\nDialogue: {text}");
            let (bytes, _, errors) = encoding.encode(&body);
            assert!(!errors);
            assert!(normalize_subtitle(bytes.into_owned()).is_none());
        }
        assert_eq!(staging.prepare(&text), None);
        assert_eq!(staging.prepare(&srt), None);
    }

    #[test]
    fn misplaced_headers_and_mixed_cue_case_preserve_caption_text() {
        let body = "; comment\r[script info]\r[Events]\rDialogue: first\r  DIALOGUE: dialogue: [Script Info]";
        let input = [UTF8_BOM, body.as_bytes()].concat();
        let fixed = String::from_utf8(normalize_subtitle(input).unwrap()).unwrap();
        assert!(fixed.starts_with("\u{feff}[Script Info]\r\n; comment"));
        assert!(!fixed.contains("[script info]"));
        assert!(fixed.ends_with("Dialogue: first\r  Dialogue: dialogue: [Script Info]"));
        assert!(normalize_subtitle(fixed.into_bytes()).is_none());
        assert_eq!(
            normalize_subtitle(
                "[Script Info]\r\n[Events]\r　dialogue: 字幕"
                    .as_bytes()
                    .to_vec()
            )
            .unwrap(),
            "[Script Info]\r\n[Events]\r   Dialogue: 字幕".as_bytes()
        );
        assert!(normalize_subtitle(b"[Events]\n; Dialogue: comment".to_vec()).is_none());
        assert!(normalize_subtitle(b"[Events]\nDialogue: binary\0".to_vec()).is_none());
    }

    #[test]
    fn repairs_utf16_gbk_lowercase_dialogue_and_bounds_255_byte_filenames() {
        let dir = TestDir::new("subtitle-repair-encodings-and-long-names");
        let mut staging = SubtitleRepairStaging::default();

        // 1. UTF-16LE BOM + lowercase `dialogue:` -> staged as valid UTF-8 with `[Script Info]`.
        let utf16_text = "[events]\r\ndialogue: Marked=0,0:00:00.00,0:00:03.00,Default,,0,0,0,,繁體與简体字幕\r\n";
        let utf16le_bytes: Vec<u8> = "\u{feff}"
            .encode_utf16()
            .chain(utf16_text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        let utf16_path = dir.join("utf16le.ass");
        fs::write(&utf16_path, &utf16le_bytes).unwrap();
        let staged_utf16 = staging.prepare(&utf16_path).expect("UTF-16LE staged");
        let staged_utf16_str = fs::read_to_string(&staged_utf16).unwrap();
        assert!(staged_utf16_str.starts_with("[Script Info]\r\n"));
        assert!(staged_utf16_str.contains("繁體與简体字幕"));
        assert!(staged_utf16_str.contains("\r\nDialogue: Marked=0,"));

        // 2. Legacy GBK non-UTF-8 CJK ASS without `[Script Info]` -> staged as valid UTF-8.
        let gbk_text = "[V4 Styles]\r\nFormat: Name, Fontname, Fontsize\r\nStyle: Default,黑体,20\r\n[Events]\r\nDialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,老旧国语配音双语字幕测试内容\r\n";
        let gbk_bytes = encoding_rs::GBK.encode(gbk_text).0.into_owned();
        assert!(std::str::from_utf8(&gbk_bytes).is_err());
        let gbk_path = dir.join("legacy_gbk.ssa");
        fs::write(&gbk_path, &gbk_bytes).unwrap();
        let staged_gbk = staging.prepare(&gbk_path).expect("GBK staged");
        let staged_gbk_str = fs::read_to_string(&staged_gbk).unwrap();
        assert!(staged_gbk_str.starts_with("[Script Info]\r\n"));
        assert!(staged_gbk_str.contains("老旧国语配音双语字幕测试内容"));

        // 3. 255-byte source filename (251-byte stem + `.ass`) must bound staged filename << 255.
        let long_name = format!("{}.ass", "a".repeat(251));
        assert_eq!(long_name.len(), 255);
        let long_path = dir.join(&long_name);
        if fs::write(
            &long_path,
            "[Events]\nDIALOGUE: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,ok",
        )
        .is_ok()
        {
            let staged_long = staging
                .prepare(&long_path)
                .expect("255-byte filename staged");
            let staged_fname = staged_long.file_name().unwrap().to_str().unwrap();
            assert!(
                staged_fname.len() <= 120,
                "unexpectedly long: {staged_fname}"
            );
            assert!(staged_fname.ends_with(".ass"));
        }
        // Direct helper check for 255-byte UTF-8 multibyte filename on any OS path length limit.
        let multibyte_name = format!("{}.ass", "字".repeat(83)); // 249 + 4 = 253 bytes
        let bounded = super::staged_file_name(7, Path::new(&multibyte_name)).unwrap();
        assert!(bounded.len() <= 120);
        assert!(bounded.starts_with("007-") && bounded.ends_with(".ass"));
    }
}
