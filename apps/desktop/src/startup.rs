pub(crate) mod forward;
mod launch;
mod local;
pub(crate) mod maintenance;
mod profile;
pub(crate) mod safe;
pub(crate) mod update;
pub(crate) use launch::{Launch, Mode};
pub use local::{Selection, check_inputs, recheck_media};
pub(crate) use local::{is_local as is_local_path, resolve as resolve_local};
#[cfg(feature = "devtools")]
pub(crate) use profile::Operation;
pub(crate) use profile::verify_package;
pub(crate) use profile::{Action as ProfileAction, parse as parse_with_profile};

use iris_base::fs_util::{FileStamp, is_symlink_or_reparse};
use std::{env, fs::File};
use tempfile::TempDir;

// Only these directories belong to a temporary launch. The Dev package
// archive and its persistent portable data also start with "iris-next-dev-".
const SESSION_PREFIX: &str = "iris-next-dev-session-";

pub(super) struct SessionDir {
    // Drop `owner` before `dir` so Windows releases `session.lock` before cleanup.
    owner: Option<File>,
    stamp: FileStamp,
    dir: Option<TempDir>,
}

impl SessionDir {
    #[cfg(test)]
    pub(super) fn from_parts(owner: File, stamp: FileStamp, dir: TempDir) -> Self {
        Self {
            owner: Some(owner),
            stamp,
            dir: Some(dir),
        }
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        self.dir
            .as_ref()
            .map_or(std::path::Path::new(""), TempDir::path)
    }

    fn owns_directory(&self) -> std::io::Result<()> {
        let path = self
            .dir
            .as_ref()
            .ok_or(std::io::ErrorKind::NotFound)?
            .path();
        let root = path.symlink_metadata()?;
        if !root.is_dir() || is_symlink_or_reparse(&root) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        FileStamp::verify(&path.join("session.lock"), Some(&self.stamp))
    }

    fn cleanup(&mut self) -> Result<(), &'static str> {
        let Some(dir) = self.dir.take() else {
            return Ok(());
        };
        let owned = {
            let path = dir.path();
            path.symlink_metadata()
                .ok()
                .filter(|root| root.is_dir() && !is_symlink_or_reparse(root))
                .and_then(|_| FileStamp::verify(&path.join("session.lock"), Some(&self.stamp)).ok())
                .is_some()
        };
        if !owned {
            // The old pathname may now identify somebody else's directory.
            let _ = dir.keep();
            self.owner = None;
            return Err("temporary session ownership changed");
        }
        self.owner = None;
        dir.close().map_err(|_| "temporary profile cleanup failed")
    }
}

impl Drop for SessionDir {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

/// Every launch owns a temporary session. The ordinary profile always lives
/// outside the directory removed by finish().
pub struct Scope {
    pub(crate) mode: Mode,
    directory: SessionDir,
    pub(crate) persistent: Option<profile::Persistent>,
    pub(crate) repair: Option<safe::RepairTarget>,
    #[cfg(feature = "devtools")]
    pub(crate) fixture: Option<profile::Fixture>,
}

impl Scope {
    pub(crate) fn acquire(mode: Mode) -> Result<Self, &'static str> {
        for key in ["IRIS_SETTINGS", "IRIS_DATA_DIR"] {
            if env::var_os(key).is_some() {
                return Err("conflicting legacy environment");
            }
        }
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = builder
            .prefix(SESSION_PREFIX)
            .tempdir()
            .map_err(|_| "cannot reserve temporary profile")?;
        let owner = File::create_new(directory.path().join("session.lock"))
            .map_err(|_| "cannot reserve session")?;
        owner.try_lock().map_err(|_| "session already in use")?;
        let stamp = owner
            .metadata()
            .and_then(|meta| FileStamp::from_file(&owner, &meta))
            .map_err(|_| "cannot verify temporary session")?;
        let scope = Self {
            mode,
            directory: SessionDir {
                owner: Some(owner),
                stamp,
                dir: Some(directory),
            },
            persistent: None,
            repair: None,
            #[cfg(feature = "devtools")]
            fixture: None,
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

    pub(crate) fn source_root(&self) -> Option<std::path::PathBuf> {
        (self.mode == Mode::Normal && self.owns_directory().is_ok())
            .then(|| self.directory.path().to_owned())
    }

    fn owns_directory(&self) -> std::io::Result<()> {
        self.directory.owns_directory()
    }

    pub fn finish(mut self) -> Result<(), &'static str> {
        self.directory.cleanup()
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        first.verify_lock().unwrap();
        first.directory.owner.as_ref().unwrap().unlock().unwrap();
        assert!(first.verify_lock().is_err());
        first.finish().unwrap();
        assert!(!path.exists());
        assert!(second.directory.path().exists());
        second.finish().unwrap();
    }

    #[test]
    fn dropping_scope_verifies_ownership_and_preserves_replaced_directory() {
        // Counterexample path: replaced directory is kept untouched on Drop without finish().
        let mut scope = Scope::acquire(Mode::Normal).unwrap();
        let path = scope.directory.path().to_path_buf();
        let displaced = tempfile::tempdir().unwrap();
        let moved = displaced.path().join("original");
        // Windows denies a parent directory rename while session.lock is open.
        // Release it only for fixture setup and lock the same file again before Drop.
        if cfg!(windows) {
            drop(scope.directory.owner.take().unwrap());
        }
        std::fs::rename(&path, &moved).unwrap();
        if cfg!(windows) {
            let owner = File::options()
                .write(true)
                .open(moved.join("session.lock"))
                .unwrap();
            owner.try_lock().unwrap();
            scope.directory.owner = Some(owner);
        }
        std::fs::create_dir(&path).unwrap();
        let bystander = path.join("bystander.txt");
        std::fs::write(&bystander, b"keep-me").unwrap();
        std::fs::write(path.join("session.lock"), b"new owner").unwrap();
        assert!(scope.owns_directory().is_err());
        drop(scope);
        assert_eq!(std::fs::read(&bystander).unwrap(), b"keep-me");
        assert_eq!(
            std::fs::read(path.join("session.lock")).unwrap(),
            b"new owner"
        );
        std::fs::remove_dir_all(&path).unwrap();

        // Normal control: dropping an owned Scope without finish() cleans up its temp directory.
        let owned = Scope::acquire(Mode::Normal).unwrap();
        let owned_path = owned.directory.path().to_path_buf();
        assert!(owned_path.exists());
        drop(owned);
        assert!(!owned_path.exists());
    }

    #[cfg(feature = "devtools")]
    #[test]
    fn closing_one_private_scope_preserves_all_other_temporary_scopes() {
        let normal = Scope::acquire(Mode::Normal).unwrap();
        let safe = Scope::acquire(Mode::Safe).unwrap();
        let first = Scope::acquire(Mode::Private).unwrap();
        let second = Scope::acquire(Mode::Private).unwrap();

        // This test only reserves the scopes. No profile has been activated.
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
