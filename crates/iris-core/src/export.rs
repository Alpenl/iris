//! Publishing files selected in a native save dialog.

use std::io::{self, Write};
use std::path::Path;

use crate::fs_util;

pub(crate) enum ExportError {
    DestinationExists,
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
    let Some(extension) = append_extension else {
        return fs_util::atomic_write(path, bytes).map_err(Into::into);
    };
    let mut dest = path.to_owned();
    if !dest.add_extension(extension) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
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
