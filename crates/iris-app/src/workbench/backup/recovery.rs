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
use iris_core::profile_restore::{checksum, journal_path, lock, pending};
use iris_core::{bounded_json, fs_util};
use serde::{Deserialize, Serialize};

use super::{MAX_RESTORE_BYTES, SectionWrite, backup_io, read_section};

pub(super) const NAMES: [&str; 4] = [
    "settings.conf",
    "keymap.json",
    "locations.json",
    "presets.json",
];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u8,
    // Slot order is part of v1. None means the section was not changed.
    sections: [Option<Entry>; 4],
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    destination: [u8; 32],
    #[serde(deserialize_with = "Option::deserialize")]
    original: Option<String>,
    installed: [u8; 32],
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn destination(path: &Path) -> io::Result<[u8; 32]> {
    // Resolve the parent, including symlinks and relative overrides, but never
    // follow a link that has replaced the config itself.
    let mut path = std::path::absolute(path)?;
    let name = path.file_name().ok_or_else(invalid)?.to_owned();
    path.pop();
    let target = path.canonicalize()?.join(name);
    Ok(checksum(target.as_os_str().as_encoded_bytes()))
}

fn encode(files: &[SectionWrite]) -> io::Result<Vec<u8>> {
    let mut journal = Journal {
        version: 1,
        sections: [const { None }; 4],
    };
    for file in files.iter().filter(|file| file.changed()) {
        if file.installed.len() > MAX_RESTORE_BYTES {
            return Err(invalid());
        }
        fs_util::create_parent(&file.path)?;
        let slot = NAMES
            .iter()
            .position(|&n| n == file.name)
            .ok_or_else(invalid)?;
        let target = destination(&file.path)?;
        if journal
            .sections
            .iter()
            .flatten()
            .any(|entry| entry.destination == target)
        {
            return Err(invalid());
        }
        journal.sections[slot] = Some(Entry {
            destination: target,
            original: file
                .original
                .as_deref()
                .map(std::str::from_utf8)
                .transpose()
                .map_err(|_| invalid())?
                .map(str::to_owned),
            installed: checksum(&file.installed),
        });
    }
    let mut bytes =
        bounded_json::encode(&journal, MAX_RESTORE_BYTES - 32).map_err(|_| invalid())?;
    bytes.extend(checksum(&bytes));
    Ok(bytes)
}

fn read_journal(path: &Path) -> io::Result<Vec<u8>> {
    read_section(path)?.ok_or_else(invalid)
}

fn clear_journal(path: &Path, expected: &[u8]) -> io::Result<()> {
    fs_util::retry_sharing_violation(|| {
        if read_journal(path)? != expected {
            return Err(invalid());
        }
        fs::remove_file(path)
    })
}

fn require_current(path: &Path, expected: Option<&[u8]>) -> io::Result<()> {
    #[cfg(test)]
    super::interruptions::checkpoint("replace", path)?;
    match read_section(path) {
        Ok(current) if current.as_deref() == expected => Ok(()),
        _ => Err(invalid()),
    }
}

fn revert(path: &Path, original: Option<&[u8]>, installed: [u8; 32]) -> io::Result<()> {
    #[cfg(test)]
    super::interruptions::checkpoint("undo", path)?;
    let current = read_section(path)?;
    if current.as_deref() == original {
        return Ok(());
    }
    if current.as_deref().map(checksum) != Some(installed) {
        return Err(invalid());
    }
    match original {
        Some(bytes) => fs_util::atomic_write_private_checked(path, bytes, || {
            require_current(path, current.as_deref())
        }),
        None => fs_util::retry_sharing_violation(|| {
            require_current(path, current.as_deref())?;
            fs::remove_file(path)
        }),
    }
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
                require_current(&file.path, file.original.as_deref())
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
    let bytes = read_journal(&path)?;
    let (data, digest) = bytes.split_at(bytes.len().checked_sub(32).ok_or_else(invalid)?);
    if checksum(data) != digest {
        return Err(invalid());
    }
    let journal: Journal = bounded_json::decode(data, MAX_RESTORE_BYTES).map_err(|_| invalid())?;
    if journal.version != 1 || journal.sections.iter().all(Option::is_none) {
        return Err(invalid());
    }
    let locations = settings.with_file_name("locations.json");
    let paths = [settings, keymap, locations.as_path(), presets];
    // Check every binding before touching even one file. Changed overrides,
    // redirected directories and records copied from another profile fail closed.
    for (entry, target) in journal.sections.iter().zip(paths) {
        if let Some(entry) = entry
            && entry.destination != destination(target)?
        {
            return Err(invalid());
        }
    }
    let mut failed = false;
    for (slot, entry) in journal.sections.into_iter().enumerate().rev() {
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
