//! Publishing files selected in a native save dialog.

use std::io::{self, Write};
use std::path::Path;

use crate::fs_util;

#[derive(Debug)]
pub(crate) enum ExportError {
    DestinationExists,
    ProtectedDestination,
    Io(io::Error),
}

impl From<io::Error> for ExportError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Only the exact path returned by the dialog is authorized for replacement.
/// When adding an extension, publish the completed file without replacing a
/// destination that may have appeared even while the temporary file was written.
pub(crate) fn write_file(
    path: &Path,
    bytes: &[u8],
    append_extension: Option<&str>,
) -> Result<(), ExportError> {
    let mut dest = path.to_owned();
    if let Some(extension) = append_extension
        && !dest.add_extension(extension)
    {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    }
    if crate::profile_restore::protected_export(&dest)? {
        return Err(ExportError::ProtectedDestination);
    }
    if append_extension.is_none() {
        // Match the owner-only Unix permissions of the auto-suffixed file below.
        return fs_util::atomic_write_private(&dest, bytes).map_err(Into::into);
    }
    fs_util::create_parent(&dest)?;
    let mut stage = tempfile::NamedTempFile::new_in(dest.parent().unwrap_or(Path::new(".")))?;
    stage.write_all(bytes)?;
    stage.as_file().sync_data()?;
    stage.persist_noclobber(dest).map_err(|err| {
        if err.error.kind() == io::ErrorKind::AlreadyExists {
            ExportError::DestinationExists
        } else {
            err.error.into()
        }
    })?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::write_file;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn confirmed_export_replaces_full_length_name_without_widening_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let chosen = dir.path().join("a".repeat(250));
        let dest = chosen.with_extension("json");
        write_file(&chosen, b"original", Some("json")).unwrap();
        let mode = || std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(), 0o600);

        write_file(&dest, b"replacement", None).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"replacement");
        assert_eq!(mode(), 0o600);
    }
}
