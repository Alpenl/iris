//! Write-ahead undo record. Its removal commits the restore. A process exit
//! anywhere before that leaves a retryable rollback, including during recovery.
//! No pathname from disk is ever opened: slots bind to the startup paths.
//! The lock excludes cooperating saves. For external editors we check the
//! observed bytes immediately before rename/unlink. An uncooperative writer
//! can still race the final filesystem call.

use std::fs;
use std::io;
use std::path::Path;

use iris_core::backup::BackupError;
use iris_core::fs_util;
use iris_core::profile_restore::{
    self, Entry, checksum, clear_journal, destination, journal_path, lock, pending,
};

use super::{MAX_RESTORE_BYTES, SectionWrite, backup_io, read_section};

pub(super) const NAMES: [&str; 4] = [
    "settings.conf",
    "keymap.json",
    "locations.json",
    "presets.json",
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
        fs_util::create_parent(&file.path)?;
        let slot = NAMES
            .iter()
            .position(|&n| n == file.name)
            .ok_or_else(invalid)?;
        let entry = Entry::capture(&file.path, file.original.as_deref(), &file.installed)?;
        if sections
            .iter()
            .flatten()
            .any(|e| e.destination == entry.destination)
        {
            return Err(invalid());
        }
        sections[slot] = Some(entry);
    }
    profile_restore::encode_journal(sections, MAX_RESTORE_BYTES)
}

fn before_replace(_path: &Path) -> io::Result<()> {
    #[cfg(test)]
    super::interruptions::checkpoint("replace", _path)?;
    Ok(())
}

fn revert(path: &Path, original: Option<&[u8]>, installed: [u8; 32]) -> io::Result<()> {
    #[cfg(test)]
    super::interruptions::checkpoint("undo", path)?;
    profile_restore::revert(path, MAX_RESTORE_BYTES, original, installed, || {
        before_replace(path)
    })
}

pub(super) fn rollback(written: &[SectionWrite]) -> Vec<&'static str> {
    let mut failed = Vec::new();
    for file in written.iter().rev().filter(|file| file.changed()) {
        if let Err(err) = revert(
            &file.path,
            file.original.as_deref(),
            checksum(&file.installed),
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

pub(super) fn install(profile: Option<&Path>, files: &[SectionWrite]) -> Result<(), BackupError> {
    let Some(profile) = profile.or_else(|| files.first().map(|file| file.path.as_path())) else {
        return Ok(());
    };
    if files.is_empty() {
        return if pending(profile).map_err(backup_io)? {
            Err(BackupError::WriteBlocked(NAMES.to_vec()))
        } else {
            Ok(())
        };
    }
    let _guard = lock(profile).map_err(backup_io)?;
    if pending(profile).map_err(backup_io)? {
        return Err(BackupError::WriteBlocked(NAMES.to_vec()));
    }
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

    let mut written = 0;
    let result = (|| {
        for (i, file) in files.iter().enumerate() {
            if !file.changed() {
                continue;
            }
            #[cfg(test)]
            super::interruptions::checkpoint("install", &file.path).map_err(backup_io)?;
            fs_util::atomic_write_private_checked(&file.path, &file.installed, || {
                before_replace(&file.path)?;
                // Losing read access to the original is a restore conflict too.
                // A later save must not replace it once the path becomes readable.
                profile_restore::require_current(
                    &file.path,
                    MAX_RESTORE_BYTES,
                    file.original.as_deref(),
                )
                .map_err(|_| invalid())
            })
            .map_err(|err| {
                if err.kind() == io::ErrorKind::InvalidData {
                    BackupError::WriteBlocked(vec![file.name])
                } else {
                    backup_io(err)
                }
            })?;
            written = i + 1;
            #[cfg(test)]
            super::interruptions::checkpoint("installed", &file.path).map_err(backup_io)?;
        }
        // An earlier file may have been edited while the later ones were installed.
        verify_installed(files)?;
        clear_journal(&path, &bytes).map_err(backup_io)
    })();
    if let Err(cause) = result {
        let failed = rollback(&files[..written]);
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
    let mut failed = false;
    for (slot, entry) in sections.into_iter().enumerate().rev() {
        let Some(entry) = entry else { continue };
        let original = entry.original.as_deref().map(str::as_bytes);
        if let Err(err) = revert(paths[slot], original, entry.installed) {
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
