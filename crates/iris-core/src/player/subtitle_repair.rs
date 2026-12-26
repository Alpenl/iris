//! File format normalization for local legacy SSA/ASS subtitles that lack a
//! `[Script Info]` section.
//!
//! FFmpeg's ASS probe only accepts text that starts with `[Script Info]`, so
//! mpv's `sub-add` rejects those old SSA files before libass can read their
//! events. Staging a repaired copy restores the missing header without
//! modifying the user's file.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

const MAX_REPAIRABLE_SUBTITLE_BYTES: u64 = 16 * 1024 * 1024;
const SCRIPT_INFO_LINE: &[u8] = b"[Script Info]\r\n";
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// Per-session private directory holding repaired subtitle copies handed to mpv.
#[derive(Default)]
pub(in crate::player) struct SubtitleRepairStaging {
    dir: Option<TempDir>,
    staged: HashMap<(PathBuf, [u8; 32]), PathBuf>,
}

impl SubtitleRepairStaging {
    /// Returns the path to give mpv for `path`, staging a repaired copy when the
    /// local SSA/ASS file is missing its `[Script Info]` section. `None` means
    /// the original path is used unchanged.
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
        let file_name = path.file_name()?.to_str()?;
        let directory = self.staging_dir()?.path().to_path_buf();
        let destination = directory.join(format!("{index:03}-{file_name}"));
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
    let byte_len = fs::metadata(path).ok()?.len();
    if byte_len == 0 || byte_len > MAX_REPAIRABLE_SUBTITLE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(byte_len as usize);
    File::open(path)
        .ok()?
        .take(MAX_REPAIRABLE_SUBTITLE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_REPAIRABLE_SUBTITLE_BYTES {
        return None;
    }
    add_script_info_header(&bytes)
}

fn add_script_info_header(bytes: &[u8]) -> Option<Vec<u8>> {
    let (bom, body) = if bytes.starts_with(UTF8_BOM) {
        bytes.split_at(UTF8_BOM.len())
    } else {
        (&[][..], bytes)
    };
    let text = std::str::from_utf8(body).ok()?;
    if text.trim_start().starts_with("[Script Info]") {
        return None;
    }
    let mut lines = text.lines().map(str::trim);
    if lines
        .clone()
        .any(|line| line.eq_ignore_ascii_case("[Script Info]"))
    {
        return None;
    }
    if !lines
        .clone()
        .any(|line| line.eq_ignore_ascii_case("[Events]"))
        || !lines.any(|line| line.starts_with("Dialogue:"))
    {
        return None;
    }
    let mut repaired = Vec::with_capacity(bytes.len() + SCRIPT_INFO_LINE.len());
    repaired.extend_from_slice(bom);
    repaired.extend_from_slice(SCRIPT_INFO_LINE);
    repaired.extend_from_slice(body);
    Some(repaired)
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
        assert_eq!(staging.prepare(&text), None);
        assert_eq!(staging.prepare(&srt), None);
    }
}
