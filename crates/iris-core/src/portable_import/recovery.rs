//! Install and recover portable data under the same profile and store locks.
//! Committing means unlinking the exact undo record. The optional user decision
//! marker is written only after commit, so a fresh target stays fresh on undo.

use std::fs::File;
use std::io;
use std::path::Path;

use super::{
    PortableImportError, PortableProfileFile as Slot, TargetBackup, io_error, validate_real_dir,
};
use crate::fs_util;
use crate::profile_restore::{
    self, Entry, StoreWriteLock, clear_journal, portable_journal_path, require_current,
};

// Slot order in the record is PortableProfileFile::ALL, never a path from disk.
// The cap includes JSON escaping of original UTF-8 files and their metadata.
type Sections = [Option<Entry>; Slot::ALL.len()];
const JOURNAL_LIMIT: usize = 128 << 20;

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

/// Always take the profile lock first. Data locks have the same order on
/// import and restart. Recent and records share a single writer lock.
pub(super) fn lock_stores(
    dir: &Path,
    includes: impl Fn(Slot) -> bool,
) -> io::Result<Vec<StoreWriteLock>> {
    let locks = [
        (
            "records.lock",
            includes(Slot::Records) || includes(Slot::Recent),
        ),
        ("queue.lock", includes(Slot::Queue)),
        ("annotations.lock", includes(Slot::Annotations)),
        ("folder-skips.lock", includes(Slot::FolderSkips)),
    ];
    for (name, needed) in locks {
        if needed && profile_restore::overlaps_override(&dir.join(name), name)? {
            return Err(invalid());
        }
    }
    locks
        .into_iter()
        .filter(|(_, needed)| *needed)
        .map(|(name, _)| fs_util::lock_file(&dir.join(name)).map(StoreWriteLock))
        .collect()
}

fn rollback<'a>(
    dir: &Path,
    written: impl DoubleEndedIterator<Item = (Slot, &'a Entry, Option<File>)>,
) -> Vec<&'static str> {
    let mut failed = Vec::new();
    for (file, entry, published) in written.rev() {
        let path = dir.join(file.file_name());
        if let Err(err) = profile_restore::revert(
            &path,
            file.max_bytes(),
            entry.original.as_deref().map(str::as_bytes),
            entry.installed,
            published,
            || Ok(()),
        ) {
            log::error!(
                "cannot undo portable import of {}: {:?}",
                file.file_name(),
                err.kind()
            );
            failed.push(file.file_name());
        }
        #[cfg(test)]
        checkpoint("undo", file);
    }
    failed
}

/// Called by startup while holding the same lock used to load the workbench.
/// Do not guess the order of two conflicting transactions.
pub fn recover_before_load(settings: &Path, _profile_lock: &File) -> io::Result<()> {
    let path = portable_journal_path(settings);
    if !profile_restore::journal_exists(&path)? {
        return Ok(());
    }
    if profile_restore::journal_exists(&profile_restore::journal_path(settings))? {
        return Err(invalid());
    }
    let dir = settings.parent().ok_or_else(invalid)?;
    validate_real_dir(dir, "target").map_err(|_| invalid())?;
    let bytes = fs_util::read_regular_file_bounded(&path, JOURNAL_LIMIT)?.ok_or_else(invalid)?;
    let sections: Sections = profile_restore::decode_journal(&bytes, JOURNAL_LIMIT)?;
    if sections.iter().all(Option::is_none) {
        return Err(invalid());
    }
    let _locks = lock_stores(dir, |file| sections[file as usize].is_some())?;
    // Validate every binding and original before changing any file. A copied
    // journal, a moved directory, or a damaged record must not permit writes.
    for (file, entry) in Slot::ALL.into_iter().zip(&sections) {
        let Some(entry) = entry else { continue };
        if profile_restore::destination(&dir.join(file.file_name()))? != entry.destination {
            return Err(invalid());
        }
        if let Some(original) = &entry.original {
            if original.len() > file.max_bytes() {
                return Err(invalid());
            }
            file.validate_bytes(original.as_bytes())
                .map_err(|_| invalid())?;
        }
    }
    let entries = Slot::ALL
        .into_iter()
        .zip(&sections)
        .filter_map(|(slot, entry)| Some((slot, entry.as_ref()?, None)));
    if !rollback(dir, entries).is_empty() {
        return Err(invalid());
    }
    clear_journal(&path, &bytes)
}

pub(super) fn install(dir: &Path, plan: &[TargetBackup]) -> Result<(), PortableImportError> {
    let settings = dir.join(Slot::Settings.file_name());
    let path = portable_journal_path(&settings);
    let mut sections: Sections = [const { None }; Slot::ALL.len()];
    for item in plan {
        let original = item.original.as_ref().map(|(bytes, _)| bytes.as_slice());
        if original != Some(item.payload.as_slice()) {
            sections[item.file as usize] =
                Some(Entry::capture(&item.path, original, &item.payload).map_err(io_error)?);
        }
    }
    let verify = || {
        for item in plan {
            require_current(&item.path, item.file.max_bytes(), Some(&item.payload)).map_err(
                |_| PortableImportError::TargetWriteBlocked(vec![item.file.file_name()]),
            )?;
        }
        Ok(())
    };
    if sections.iter().all(Option::is_none) {
        return verify();
    }
    let bytes = profile_restore::encode_journal(&sections, JOURNAL_LIMIT).map_err(io_error)?;
    fs_util::atomic_write_private_checked(&path, &bytes, || {
        if profile_restore::pending(&settings)? {
            return Err(invalid());
        }
        Ok(())
    })
    .map_err(io_error)?;
    let mut written = Vec::with_capacity(plan.len());
    let result = (|| {
        for item in plan {
            let Some(entry) = &sections[item.file as usize] else {
                continue;
            };
            let published =
                fs_util::atomic_write_private_checked(&item.path, &item.payload, || {
                    profile_restore::require_original(
                        &item.path,
                        item.file.max_bytes(),
                        item.original.as_ref(),
                    )
                })
                .map_err(|e| match e.kind() {
                    io::ErrorKind::InvalidData => {
                        PortableImportError::TargetWriteBlocked(vec![item.file.file_name()])
                    }
                    io::ErrorKind::InvalidInput => {
                        PortableImportError::UnsafeTargetEntry(item.file.file_name())
                    }
                    _ => io_error(e),
                })?;
            written.push((item.file, entry, Some(published)));
            #[cfg(test)]
            checkpoint("install", item.file);
        }
        verify()?;
        clear_journal(&path, &bytes).map_err(io_error)
    })();
    if let Err(cause) = result {
        let failed = rollback(dir, written.into_iter());
        if !failed.is_empty() {
            return Err(PortableImportError::RollbackIncomplete(failed));
        }
        clear_journal(&path, &bytes).map_err(io_error)?;
        return Err(cause);
    }
    Ok(())
}

#[cfg(test)]
fn checkpoint(phase: &str, file: Slot) {
    if std::env::var("IRIS_TEST_PORTABLE_STOP").ok()
        == Some(format!("{phase}:{}", file.file_name()))
    {
        std::process::exit(91);
    }
}

#[cfg(all(test, unix))]
#[test]
fn portable_store_unlock_exposes_imported_rating_to_immediate_refresh() {
    use crate::media_uri::MediaUri;
    use crate::store::Store;
    use crate::test_util::TestDir;

    let dir = TestDir::new("portable-annotation-lock");
    let mut store = Store::load_from_dir(dir.path());
    let locks = lock_stores(dir.path(), |slot| slot == Slot::Annotations).unwrap();
    // A concurrent child may retain this open file description through commit.
    let inherited = locks[0].0.try_clone().unwrap();
    std::fs::write(
        dir.join("annotations.json"),
        br#"{"https://example.org/video":{"rating":4}}"#,
    )
    .unwrap();
    let uri = MediaUri::parse("https://example.org/video");
    store.refresh_from_disk();
    assert!(store.annotations(&uri).is_none());

    drop(locks);
    store.refresh_from_disk();
    assert_eq!(store.annotations(&uri).map(|item| item.rating), Some(4));
    drop(inherited);
}

#[cfg(test)]
#[test]
fn portable_rating_is_adopted_under_the_writer_lock_and_fences_late_snapshots() {
    use crate::media_uri::MediaUri;
    use crate::store::Store;
    use crate::test_util::TestDir;

    let dir = TestDir::new("portable-annotation-snapshot");
    let mut store = Store::load_from_dir(dir.path());
    let late = store
        .annotation_target()
        .unwrap()
        .transact(None, "host", |_, _| Ok(std::sync::Arc::new(())), || Ok(()))
        .unwrap();
    let locks = lock_stores(dir.path(), |slot| slot == Slot::Annotations).unwrap();
    let path = dir.join("annotations.json");
    let uri = MediaUri::parse("https://example.org/video");
    std::fs::write(&path, br#"{"https://example.org/video":{"rating":4}}"#).unwrap();
    store.reload_imported_annotations(dir.path());
    assert_eq!(store.annotations(&uri).map(|item| item.rating), Some(4));
    assert!(!store.apply_annotation_snapshot(late).unwrap());

    // A failed reread retains the last view and prevents subsequent writes.
    std::fs::write(&path, b"broken").unwrap();
    store.reload_imported_annotations(dir.path());
    assert!(store.is_annotations_write_blocked());
    assert_eq!(store.annotations(&uri).map(|item| item.rating), Some(4));
    drop(locks);
}
