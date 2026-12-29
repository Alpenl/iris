mod launch;
mod local;
pub(crate) use launch::{Launch, Mode};
pub use local::{Selection, check_inputs, recheck_media};

use std::{env, fs::File};
use tempfile::TempDir;

/// No installed profile, credential service, update channel or external IPC in the M0 build.
/// Each invocation reserves its own directory, even if an older instance is running.
pub struct Scope {
    pub(crate) mode: Mode,
    owner: File,
    directory: TempDir,
}

impl Scope {
    pub(crate) fn acquire(mode: Mode) -> Result<Self, &'static str> {
        for key in ["IRIS_SETTINGS", "IRIS_DATA_DIR"] {
            if env::var_os(key).is_some() {
                return Err("conflicting legacy environment");
            }
        }
        let directory = tempfile::Builder::new()
            .prefix("iris-next-dev-")
            .tempdir()
            .map_err(|_| "cannot reserve temporary profile")?;
        let owner = File::create_new(directory.path().join("session.lock"))
            .map_err(|_| "cannot reserve session")?;
        owner.try_lock().map_err(|_| "session already in use")?;
        let scope = Self {
            mode,
            owner,
            directory,
        };
        #[cfg(feature = "devtools")]
        scope.verify_lock()?;
        Ok(scope)
    }

    #[cfg(any(test, feature = "devtools"))]
    fn verify_lock(&self) -> Result<(), &'static str> {
        let second = File::options()
            .write(true)
            .open(self.directory.path().join("session.lock"))
            .map_err(|_| "cannot reopen session lock")?;
        match second.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) => Ok(()),
            _ => Err("session lock is not exclusive"),
        }
    }

    pub fn finish(self) -> Result<(), &'static str> {
        drop(self.owner);
        self.directory
            .close()
            .map_err(|_| "temporary profile cleanup failed")
    }
}

/// Only the final component is shown. Do not alter the granted file path.
pub fn file_title(path: &std::path::Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .replace(iris_base::text::is_control_or_bidi, "�")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn title_keeps_the_file_name_without_path_or_format_overrides() {
        let path = PathBuf::from("a/私有/01\n\u{202e}中文 #1.mp4");
        assert_eq!(file_title(&path), "01��中文 #1.mp4");
        assert!(path.to_string_lossy().contains('\u{202e}'));
    }

    #[test]
    fn simultaneous_scopes_do_not_share_lock_or_lifetime() {
        let first = Scope::acquire(Mode::Normal).unwrap();
        let second = Scope::acquire(Mode::Normal).unwrap();
        let path = first.directory.path().to_path_buf();
        assert_ne!(path, second.directory.path());
        first.verify_lock().unwrap();
        first.owner.unlock().unwrap();
        assert!(first.verify_lock().is_err());
        first.finish().unwrap();
        assert!(!path.exists());
        assert!(second.directory.path().exists());
        second.finish().unwrap();
    }

    #[cfg(feature = "devtools")]
    #[test]
    fn closing_one_private_scope_preserves_all_other_temporary_scopes() {
        let normal = Scope::acquire(Mode::Normal).unwrap();
        let safe = Scope::acquire(Mode::Safe).unwrap();
        let first = Scope::acquire(Mode::Private).unwrap();
        let second = Scope::acquire(Mode::Private).unwrap();

        // Synthetic markers test directory isolation only. The current
        // desktop does not have a persistent profile or a history store.
        let marker = |scope: &Scope| scope.directory.path().join("marker");
        for (scope, value) in [
            (&normal, "normal"),
            (&safe, "safe"),
            (&first, "first"),
            (&second, "second"),
        ] {
            scope.verify_lock().unwrap();
            assert!(!marker(scope).exists());
            std::fs::write(marker(scope), value).unwrap();
        }
        let path = first.directory.path().to_owned();
        first.finish().unwrap();
        assert!(!path.exists());
        for (scope, value) in [(second, "second"), (safe, "safe"), (normal, "normal")] {
            scope.verify_lock().unwrap();
            assert_eq!(std::fs::read_to_string(marker(&scope)).unwrap(), value);
            scope.finish().unwrap();
        }
    }
}
