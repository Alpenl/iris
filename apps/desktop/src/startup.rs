use std::{env, fs::File, path::PathBuf};
use tempfile::TempDir;

/// No installed profile, credential service, update channel or external IPC in the M0 build.
/// Each invocation reserves its own directory, even if an older instance is running.
pub struct Scope {
    owner: File,
    directory: TempDir,
}

impl Scope {
    pub fn acquire() -> Result<Self, &'static str> {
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
        let scope = Self { owner, directory };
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

pub fn local_file(path: PathBuf) -> Result<PathBuf, &'static str> {
    const INVALID: &str = "expected a readable local file";
    if !path.is_file() {
        return Err(INVALID);
    }
    let path = path.canonicalize().map_err(|_| INVALID)?;
    File::open(&path).map_err(|_| INVALID)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simultaneous_scopes_do_not_share_lock_or_lifetime() {
        let first = Scope::acquire().unwrap();
        let second = Scope::acquire().unwrap();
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
}
