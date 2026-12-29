//! A device-only draft outside the library, portable works and sync records.
//! Submit both reads and replacements through the ordinary profile writer.
use crate::db::{Database, DbError};
use iris_base::{
    bounded_json,
    fs_util::{
        FileStamp, atomic_write_private_checked, new_file::NewFile, read_stamped_file_bounded,
    },
    text::has_control_or_bidi,
};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    io::{self, Cursor, ErrorKind, Write},
    path::Path,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const FILE: &str = "feedback-draft.json";
const MAX_DRAFT_BYTES: usize = 24 * 1024;
pub const SCREENSHOT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u8,
    profile: u64,
    generation: u64,
    author: Option<String>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Revision {
    profile: u64,
    session: u64,
    generation: u64,
    stamp: Option<FileStamp>,
}

impl Revision {
    /// Order notifications within this profile session only. A generation
    /// alone is not a comparison token for a replace or a restore.
    pub fn generation(self) -> u64 {
        self.generation
    }
}

pub struct Draft {
    revision: Revision,
    author: Option<String>,
}

impl Draft {
    pub fn text(&self) -> Option<&str> {
        self.author.as_deref()
    }
    pub fn revision(&self) -> Revision {
        self.revision
    }
}

fn valid(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().nth(4000).is_none()
        && !has_control_or_bidi(text)
        && !text.contains(['\u{2028}', '\u{2029}'])
}

fn owner(db: &Database<'_>, profile: u64, session: u64) -> Result<(), DbError> {
    if db.profile_id() != profile || db.session_id() != session {
        return Err(DbError::Stale);
    }
    db.revision()?;
    Ok(())
}

pub fn load(db: &Database<'_>, profile: u64, session: u64) -> Result<Draft, DbError> {
    owner(db, profile, session)?;
    let _guard = db.profile().publish_guard()?;
    let path = db.profile().checked_file(FILE)?;
    let (generation, stamp, author) = match read_stamped_file_bounded(&path, MAX_DRAFT_BYTES)? {
        None => (0, None, None),
        Some((bytes, stamp)) => {
            let stored: Stored = bounded_json::decode_exact(&bytes, MAX_DRAFT_BYTES)
                .map_err(|_| DbError::Corrupt)?;
            if stored.version != 1 {
                return Err(DbError::Unsupported);
            }
            if stored.profile != profile {
                return Err(DbError::Stale);
            }
            if stored.generation == 0 || stored.author.as_deref().is_some_and(|text| !valid(text)) {
                return Err(DbError::Corrupt);
            }
            (stored.generation, Some(stamp), stored.author)
        }
    };
    FileStamp::verify(&db.profile().checked_file(FILE)?, stamp.as_ref())?;
    Ok(Draft {
        revision: Revision {
            profile,
            session,
            generation,
            stamp,
        },
        author,
    })
}

/// A deletion publishes a new revision without any text, preventing a
/// concurrent window that had observed absence from resurrecting a draft.
pub fn replace(
    db: &mut Database<'_>,
    base: Revision,
    author: Option<&str>,
    mut allowed: impl FnMut() -> bool,
) -> Result<Draft, DbError> {
    owner(db, base.profile, base.session)?;
    if !allowed() {
        return Err(DbError::Stale);
    }
    if author.is_some_and(|text| !valid(text)) {
        return Err(DbError::Invalid);
    }
    let generation = base.generation.checked_add(1).ok_or(DbError::Limit)?;
    let stored = Stored {
        version: 1,
        profile: base.profile,
        generation,
        author: author.map(str::to_owned),
    };
    let bytes = bounded_json::encode(&stored, MAX_DRAFT_BYTES).map_err(|_| DbError::Limit)?;
    let _guard = db.profile().publish_guard()?;
    let path = db.profile().checked_file(FILE)?;
    FileStamp::verify(&path, base.stamp.as_ref())?;
    let handle = atomic_write_private_checked(&path, &bytes, || {
        FileStamp::verify(&db.profile().checked_file(FILE)?, base.stamp.as_ref())?;
        if !allowed() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(())
    })?;
    let stamp = FileStamp::published(&path, handle)?;
    FileStamp::verify(&db.profile().checked_file(FILE)?, Some(&stamp))?;
    Ok(Draft {
        revision: Revision {
            generation,
            stamp: Some(stamp),
            ..base
        },
        author: stored.author,
    })
}

/// Write just the reviewed snapshot to a fresh file in the selected folder.
/// No profile, receipt, attachment path or automatic report queue is involved.
pub fn export(
    folder: &Path,
    text: &str,
    screenshot: Option<&[u8]>,
    mut allowed: impl FnMut() -> bool,
) -> io::Result<()> {
    if !allowed() {
        return Err(ErrorKind::Interrupted.into());
    }
    if text.is_empty() || text.len() > MAX_DRAFT_BYTES {
        return Err(ErrorKind::InvalidInput.into());
    }
    let name = if screenshot.is_some() {
        "iris-feedback.zip"
    } else {
        "iris-feedback.txt"
    };
    let output = NewFile::selected(&folder.join(name))?;
    let bytes = match screenshot {
        Some(png) => Cow::Owned(archive(text, png)?),
        None => Cow::Borrowed(text.as_bytes()),
    };
    if !allowed() {
        return Err(ErrorKind::Interrupted.into());
    }
    let mut pending = output.stage(bytes.len() as u64, None)?;
    pending.append(&bytes)?;
    pending.publish(allowed)?;
    Ok(())
}

fn archive(text: &str, screenshot: &[u8]) -> io::Result<Vec<u8>> {
    if screenshot.len() > SCREENSHOT_BYTES || !screenshot.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .unix_permissions(0o600);
    for (name, bytes) in [
        ("iris-feedback.txt", text.as_bytes()),
        ("screenshot.png", screenshot),
    ] {
        zip.start_file(name, options).map_err(io::Error::other)?;
        zip.write_all(bytes)?;
    }
    Ok(zip.finish().map_err(io::Error::other)?.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Profile, ProfileMode};
    use tempfile::TempDir;

    fn read(db: &Database<'_>) -> Draft {
        load(db, db.profile_id(), db.session_id()).unwrap()
    }

    #[test]
    fn saves_recover_across_restarts_but_prior_sessions_and_old_windows_cannot_replace_them() {
        let dir = TempDir::new().unwrap();
        let profile = Profile::open(dir.path(), ProfileMode::Normal).unwrap();
        let mut db = Database::open(&profile).unwrap();
        let first = read(&db).revision();
        let saved = replace(&mut db, first, Some("用户选择保存的草稿"), || true).unwrap();
        assert_eq!(read(&db).text(), saved.text());
        assert!(matches!(
            replace(&mut db, first, None, || true),
            Err(DbError::Conflict)
        ));
        let prior = saved.revision();
        drop(db);
        drop(profile);
        let profile = Profile::open(dir.path(), ProfileMode::Normal).unwrap();
        let mut db = Database::open(&profile).unwrap();
        assert!(matches!(
            replace(&mut db, prior, None, || true),
            Err(DbError::Stale)
        ));
        let current = read(&db);
        assert_eq!(current.text(), Some("用户选择保存的草稿"));
        let empty = replace(&mut db, current.revision(), None, || true).unwrap();
        assert!(empty.text().is_none());
        assert!(read(&db).text().is_none());
        assert!(matches!(
            replace(&mut db, current.revision(), Some("过期"), || true),
            Err(DbError::Conflict)
        ));
    }

    #[test]
    fn cancellation_during_sync_and_invalid_inputs_leave_the_published_text_untouched() {
        let dir = TempDir::new().unwrap();
        let profile = Profile::open(dir.path(), ProfileMode::Normal).unwrap();
        let mut db = Database::open(&profile).unwrap();
        let base = read(&db).revision();
        let old = replace(&mut db, base, Some("原文"), || true)
            .unwrap()
            .revision();
        let mut calls = 0;
        assert!(
            replace(&mut db, old, Some("替换"), || {
                calls += 1;
                calls < 2
            })
            .is_err()
        );
        assert!(calls >= 2);
        for text in ["", "内容\n含摘要", &"字".repeat(4001)] {
            assert!(replace(&mut db, old, Some(text), || true).is_err());
        }
        assert_eq!(read(&db).text(), Some("原文"));
        assert!(load(&db, db.profile_id(), db.session_id() + 1).is_err());
    }

    #[test]
    fn a_foreign_or_malformed_draft_never_becomes_an_overwrite_baseline() {
        use std::fs;
        let dir = TempDir::new().unwrap();
        let profile = Profile::open(dir.path(), ProfileMode::Normal).unwrap();
        let mut db = Database::open(&profile).unwrap();
        let empty = read(&db).revision();
        let revision = replace(&mut db, empty, Some("原文"), || true)
            .unwrap()
            .revision();
        let path = profile.checked_file(FILE).unwrap();
        let foreign = Stored {
            version: 1,
            profile: db.profile_id() ^ 1,
            generation: 1,
            author: Some("别的资料".into()),
        };
        let bytes = bounded_json::encode(&foreign, MAX_DRAFT_BYTES).unwrap();
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(
            load(&db, db.profile_id(), db.session_id()),
            Err(DbError::Stale)
        ));
        assert!(replace(&mut db, revision, None, || true).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::write(&path, b"{invalid").unwrap();
        assert!(matches!(
            load(&db, db.profile_id(), db.session_id()),
            Err(DbError::Corrupt)
        ));
        assert!(replace(&mut db, revision, Some("过期写入"), || true).is_err());
        assert_eq!(fs::read(path).unwrap(), b"{invalid");
    }

    // A synthetic 1 × 1 opaque RGBA PNG. No path or metadata.
    const PIXEL: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6,
        0, 0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 144, 183, 175, 255,
        15, 0, 3, 59, 1, 221, 36, 178, 204, 120, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    #[test]
    fn a_published_zip_contains_exactly_the_reviewed_files_and_no_source_names() {
        use std::{fs, io::Read};
        let destination = TempDir::new().unwrap();
        let text = "  测试内容 🎬  \n\n本机错误摘要\nplayer open 1\n";
        export(destination.path(), text, Some(PIXEL), || true).unwrap();
        let target = destination.path().join("iris-feedback.zip");
        let mut zip = zip::ZipArchive::new(fs::File::open(&target).unwrap()).unwrap();
        assert_eq!(zip.len(), 2);
        for (name, expected) in [
            ("iris-feedback.txt", text.as_bytes()),
            ("screenshot.png", PIXEL),
        ] {
            let entry = zip.by_name(name).unwrap();
            assert_eq!(entry.compression(), CompressionMethod::Stored);
            assert_eq!(entry.size(), expected.len() as u64);
            let mut body = Vec::new();
            entry
                .take((expected.len() + 1) as u64)
                .read_to_end(&mut body)
                .unwrap();
            assert_eq!(body, expected);
        }
        drop(zip);
        let before = fs::read(&target).unwrap();
        let error = export(destination.path(), "其他窗口", Some(PIXEL), || true).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(before, fs::read(target).unwrap());
        assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 1);
    }

    #[test]
    fn malformed_and_oversized_attachments_never_fall_back_to_text_delivery() {
        let dir = TempDir::new().unwrap();
        let mut excess = PIXEL.to_vec();
        excess.resize(SCREENSHOT_BYTES + 1, 0);
        for picture in [excess.as_slice(), b"synthetic", b""] {
            let error =
                export(dir.path(), "仅随确认的截图导出", Some(picture), || true).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn cancel_or_a_new_owner_after_staging_never_publishes_our_bytes() {
        use std::fs;
        for screenshot in [None, Some(PIXEL)] {
            let file = if screenshot.is_some() {
                "iris-feedback.zip"
            } else {
                "iris-feedback.txt"
            };
            for cancel in [true, false] {
                let dir = TempDir::new().unwrap();
                let target = dir.path().join(file);
                let mut staged = false;
                let error = export(dir.path(), "等待发布的文字", screenshot, || {
                    if !staged && fs::read_dir(dir.path()).unwrap().next().is_some() {
                        staged = true;
                        assert!(!target.exists());
                        if cancel {
                            return false;
                        }
                        fs::write(&target, b"other publisher").unwrap();
                    }
                    true
                })
                .unwrap_err();
                assert!(staged);
                if cancel {
                    assert_eq!(error.kind(), ErrorKind::Interrupted);
                    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
                } else {
                    assert_eq!(error.kind(), ErrorKind::AlreadyExists);
                    assert_eq!(fs::read(target).unwrap(), b"other publisher");
                    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
                }
            }
        }
    }
}
