//! An explicit offline repair moves only a reviewed, unreadable input into
//! a fresh private folder. Neither a failed parse nor cancellation may write.
use super::{Config, DeviceFile, SETTINGS, Slot, StartupFile, conflict};
use crate::Profile;
use iris_base::fs_util::{self, FileStamp};
use std::{fs, io, path::PathBuf};

pub struct DamagedFile {
    name: &'static str,
    session: u64,
    original: (Vec<u8>, FileStamp),
}

impl DeviceFile<'_> {
    /// Inspect each section; damaged files are never auto-repaired.
    pub fn damaged<T: serde::de::DeserializeOwned + serde::Serialize + 'static>(
        mut self,
        valid: impl FnOnce(T) -> bool,
    ) -> io::Result<Option<DamagedFile>> {
        match self.read::<T>() {
            Ok(None) => Ok(None),
            Ok(Some(v)) => {
                if valid(v) {
                    Ok(None)
                } else {
                    DamagedFile::review(self.file)
                }
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidData => DamagedFile::review(self.file),
            Err(e) => Err(e),
        }
    }
}

impl DamagedFile {
    crate::getters! {
        pub fn name(&self) -> &'static str { self.name }
    }
    pub fn settings(profile: &Profile) -> io::Result<Option<Self>> {
        let file = Slot::open(profile, SETTINGS)?;
        match Config::open(profile) {
            Ok(_) => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => Self::review(file),
            Err(error) => Err(error),
        }
    }

    pub fn startup(
        profile: &Profile,
        valid: impl FnOnce(&[u8]) -> bool,
    ) -> io::Result<Option<Self>> {
        let file = Slot::open(profile, StartupFile::NAME)?;
        if file.bytes().is_none_or(valid) {
            return Ok(None);
        }
        Self::review(file)
    }

    fn review(file: Slot<'_>) -> io::Result<Option<Self>> {
        file.verify()?;
        Ok(Some(Self {
            name: file.name,
            session: file.profile.session_id(),
            original: file.baseline.ok_or_else(conflict)?,
        }))
    }

    pub fn preserve(self, profile: &Profile) -> io::Result<PathBuf> {
        if profile.session_id() != self.session {
            return Err(conflict());
        }
        let _guard = profile.publish_guard()?;
        let file = Slot {
            profile,
            name: self.name,
            baseline: Some(self.original),
        };
        file.verify()?;
        let source = profile.checked_file(self.name)?;
        // Disarm cleanup before moving the user's only copy. No existing
        // recovery directory or previous repair can be a destination.
        let folder = tempfile::Builder::new()
            .prefix("recovery-")
            .tempdir_in(profile.root()?)?
            .keep();
        let saved = folder.join(self.name);
        let meta = folder.symlink_metadata()?;
        if !meta.is_dir() || fs_util::is_symlink_or_reparse(&meta) {
            return Err(conflict());
        }
        FileStamp::verify(&saved, None)?;
        file.verify()?;
        fs::rename(source, &saved)?;
        let (bytes, _) = file.baseline.ok_or_else(conflict)?;
        let preserved = fs_util::open_regular_file(&saved)?.ok_or_else(conflict)?;
        if !fs_util::file_matches_bytes(preserved, &bytes)? {
            return Err(conflict());
        }
        Ok(saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProfileMode;

    #[test]
    fn no_automatic_write_or_overwrite_on_damage_replacement_or_repeat() {
        let folder = tempfile::tempdir().unwrap();
        let profile = Profile::create(folder.path(), ProfileMode::Normal, false).unwrap();
        let path = profile.root().unwrap().join(SETTINGS);
        assert!(DamagedFile::settings(&profile).unwrap().is_none());
        fs::write(&path, b"[broken").unwrap();
        let stale = DamagedFile::settings(&profile).unwrap().unwrap();
        fs::write(&path, b"[broken2").unwrap();
        assert!(stale.preserve(&profile).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"[broken2");
        let saved = DamagedFile::settings(&profile)
            .unwrap()
            .unwrap()
            .preserve(&profile)
            .unwrap();
        assert!(!path.exists());
        assert!(Config::open(&profile).is_ok());
        fs::write(&path, b"[broken3").unwrap();
        let next = DamagedFile::settings(&profile)
            .unwrap()
            .unwrap()
            .preserve(&profile)
            .unwrap();
        assert_ne!(next, saved);
        assert_eq!(fs::read(saved).unwrap(), b"[broken2");
        assert_eq!(fs::read(next).unwrap(), b"[broken3");
    }
}
