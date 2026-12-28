//! Write-ahead undo record. Its removal commits the restore. A process exit
//! anywhere before that leaves a retryable rollback, including during recovery.
//! No pathname from disk is ever opened: slots bind to the startup paths.
//! The lock excludes cooperating saves. For external editors we check the
//! observed bytes immediately before rename/unlink. An uncooperative writer
//! can still race the final filesystem call.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use iris_core::backup::BackupError;
use iris_core::fs_util;
use iris_core::profile_restore::{
    self, Entry, PortableProfileFile, checksum, clear_journal, destination, journal_path, lock,
    pending,
};

use super::{MAX_RESTORE_BYTES, SectionWrite, backup_io, read_section};

pub(super) const NAMES: [&str; 4] = [
    PortableProfileFile::Settings.file_name(),
    PortableProfileFile::Keymap.file_name(),
    PortableProfileFile::Bookmarks.file_name(),
    PortableProfileFile::Presets.file_name(),
];

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn encode(files: &[SectionWrite]) -> io::Result<Vec<u8>> {
    let mut sections: [Option<Entry>; 4] = [const { None }; 4];
    for file in files.iter().filter(|file| file.changed()) {
        if file.installed.len() > MAX_RESTORE_BYTES {
            return Err(invalid());
        }
        let slot = NAMES
            .iter()
            .position(|&n| n == file.name)
            .ok_or_else(invalid)?;
        sections[slot] = Some(Entry::capture(
            &file.path,
            file.original_bytes(),
            &file.installed,
        )?);
    }
    profile_restore::encode_journal(sections, MAX_RESTORE_BYTES)
}

fn before_replace(_path: &Path) -> io::Result<()> {
    #[cfg(test)]
    super::interruptions::checkpoint("replace", _path)?;
    Ok(())
}

fn revert(
    path: &Path,
    original: Option<&[u8]>,
    installed: [u8; 32],
    published: Option<fs::File>,
) -> io::Result<()> {
    #[cfg(test)]
    super::interruptions::checkpoint("undo", path)?;
    profile_restore::revert(
        path,
        MAX_RESTORE_BYTES,
        original,
        installed,
        published,
        || before_replace(path),
    )
}

pub(super) fn rollback<'a>(
    written: impl DoubleEndedIterator<Item = (&'a SectionWrite, Option<fs::File>)>,
) -> Vec<&'static str> {
    let mut failed = Vec::new();
    for (file, published) in written.rev() {
        if let Err(err) = revert(
            &file.path,
            file.original_bytes(),
            checksum(&file.installed),
            published,
        ) {
            log::error!(
                "cannot roll back {} after profile restore: {:?}",
                file.name,
                err.kind()
            );
            failed.push(file.name);
        }
    }
    failed
}

fn verify_installed(files: &[SectionWrite]) -> Result<(), BackupError> {
    for file in files {
        if !matches!(read_section(&file.path), Ok(Some(current)) if current == file.installed) {
            return Err(BackupError::WriteBlocked(vec![file.name]));
        }
    }
    Ok(())
}

// Check all destinations, including unselected stores that have not created
// their first file yet. A collision makes both names unsafe to save.
fn checked_targets(
    paths: [Option<&Path>; 4],
    active: [bool; 4],
) -> Result<[Option<&Path>; 4], BackupError> {
    let selected = std::array::from_fn(|i| paths[i].filter(|_| active[i]));
    for (i, path) in selected.iter().enumerate() {
        let Some(path) = path else { continue };
        for (j, other) in paths.iter().enumerate() {
            if active[j] && j <= i {
                continue; // Already checked this pair of selected files.
            }
            if let Some(other) = other
                && other.file_name().is_some()
                && profile_restore::destinations_overlap(path, other).map_err(backup_io)?
            {
                return Err(BackupError::WriteBlocked(vec![NAMES[i], NAMES[j]]));
            }
        }
        if profile_restore::reserved_destination(paths[0].unwrap_or(path), path, NAMES[i])
            .map_err(backup_io)?
        {
            return Err(BackupError::WriteBlocked(vec![NAMES[i]]));
        }
    }
    Ok(selected)
}

// Hold every override lock through commit or undo. A journal in the root
// directory is ours during recovery. Another directory must be clear.
fn guard_overrides(
    profile: &Path,
    selected: [Option<&Path>; 4],
) -> Result<Vec<fs::File>, BackupError> {
    let guards = profile_restore::lock_overrides(profile, selected.into_iter().flatten())
        .map_err(backup_io)?;
    let mut blocked = Vec::new();
    for (i, path) in selected.into_iter().enumerate() {
        if let Some(path) = path
            && path.parent() != profile.parent()
            && pending(path).map_err(backup_io)?
            // Compare the journal slots, never the targets of terminal symlinks.
            && destination(&journal_path(path)).map_err(backup_io)?
                != destination(&journal_path(profile)).map_err(backup_io)?
        {
            blocked.push(NAMES[i]);
        }
    }
    if blocked.is_empty() {
        Ok(guards)
    } else {
        Err(BackupError::WriteBlocked(blocked))
    }
}

pub(super) fn install(
    paths: &[Option<PathBuf>; 4],
    files: &[SectionWrite],
) -> Result<(), BackupError> {
    let Some(profile) = paths[0]
        .as_deref()
        .or_else(|| files.first().map(|file| file.path.as_path()))
    else {
        return Ok(());
    };
    if files.is_empty() {
        return if pending(profile).map_err(backup_io)? {
            Err(BackupError::WriteBlocked(NAMES.to_vec()))
        } else {
            Ok(())
        };
    }
    let selected = checked_targets(
        paths.each_ref().map(Option::as_deref),
        NAMES.map(|name| files.iter().any(|f| f.name == name)),
    )?;
    let _guard = lock(profile).map_err(backup_io)?;
    if pending(profile).map_err(backup_io)? {
        return Err(BackupError::WriteBlocked(NAMES.to_vec()));
    }
    let _overrides = guard_overrides(profile, selected)?;
    if !files.iter().any(SectionWrite::changed) {
        return verify_installed(files);
    }
    let path = journal_path(profile);
    let bytes = encode(files).map_err(backup_io)?;
    #[cfg(test)]
    super::interruptions::checkpoint("journal", &path).map_err(backup_io)?;
    fs_util::atomic_write_private_checked(&path, &bytes, || {
        if pending(profile)? {
            return Err(invalid());
        }
        Ok(())
    })
    .map_err(|err| {
        if pending(profile).unwrap_or(true) {
            BackupError::WriteBlocked(NAMES.to_vec())
        } else {
            backup_io(err)
        }
    })?;

    let mut written = Vec::with_capacity(files.len());
    let result = (|| {
        for file in files.iter().filter(|file| file.changed()) {
            #[cfg(test)]
            super::interruptions::checkpoint("install", &file.path).map_err(backup_io)?;
            let published =
                fs_util::atomic_write_private_checked(&file.path, &file.installed, || {
                    before_replace(&file.path)?;
                    // Losing read access to the original is a restore conflict too.
                    // A later save must not replace it once the path becomes readable.
                    profile_restore::require_original(
                        &file.path,
                        MAX_RESTORE_BYTES,
                        file.original.as_ref(),
                    )
                })
                .map_err(|err| {
                    if err.kind() == io::ErrorKind::InvalidData {
                        BackupError::WriteBlocked(vec![file.name])
                    } else {
                        backup_io(err)
                    }
                })?;
            written.push((file, Some(published)));
            #[cfg(test)]
            super::interruptions::checkpoint("installed", &file.path).map_err(backup_io)?;
        }
        // An earlier file may have been edited while the later ones were installed.
        verify_installed(files)?;
        clear_journal(&path, &bytes).map_err(backup_io)
    })();
    if let Err(cause) = result {
        let failed = rollback(written.into_iter());
        if !failed.is_empty() {
            return Err(BackupError::RollbackIncomplete(failed));
        }
        if clear_journal(&path, &bytes).is_err() {
            return Err(BackupError::WriteBlocked(NAMES.to_vec()));
        }
        return Err(cause);
    }
    #[cfg(test)]
    super::interruptions::checkpoint("committed", &path).unwrap();
    Ok(())
}

pub(in crate::workbench) fn recover_before_load(
    settings: &Path,
    keymap: &Path,
    presets: &Path,
) -> io::Result<Option<fs::File>> {
    // Keep the guard alive through all startup reads. Checking for a journal
    // alone would miss an entire restore between two section reads.
    let guard = match lock(settings) {
        Ok(guard) => guard,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            ) && !pending(settings)? =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    if !pending(settings)? {
        return Ok(Some(guard));
    }
    let path = journal_path(settings);
    iris_core::portable_import::recover_before_load(settings, &guard)?;
    if !pending(settings)? {
        return Ok(Some(guard));
    }
    let bytes = read_section(&path)?.ok_or_else(invalid)?;
    let sections: [Option<Entry>; 4] = profile_restore::decode_journal(&bytes, MAX_RESTORE_BYTES)?;
    if sections.iter().all(Option::is_none) {
        return Err(invalid());
    }
    let locations = settings.with_file_name("locations.json");
    let paths = [settings, keymap, locations.as_path(), presets];
    // Check every binding before touching even one file. Changed overrides,
    // redirected directories and records copied from another profile fail closed.
    for (entry, target) in sections.iter().zip(paths) {
        if let Some(entry) = entry
            && entry.destination != destination(target)?
        {
            return Err(invalid());
        }
    }
    let selected = checked_targets(paths.map(Some), sections.each_ref().map(Option::is_some))
        .map_err(|_| invalid())?;
    let _overrides = guard_overrides(settings, selected).map_err(|_| invalid())?;
    let mut failed = false;
    for (slot, entry) in sections.into_iter().enumerate().rev() {
        let Some(entry) = entry else { continue };
        let original = entry.original.as_deref().map(str::as_bytes);
        if let Err(err) = revert(paths[slot], original, entry.installed, None) {
            log::error!(
                "cannot recover {} after profile restore: {:?}",
                NAMES[slot],
                err.kind()
            );
            failed = true;
        }
    }
    if failed {
        return Err(invalid());
    }
    clear_journal(&path, &bytes)?;
    Ok(Some(guard))
}
