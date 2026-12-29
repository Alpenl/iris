//! Grant access only to the temporary directory reserved by this launch.
use super::{Mode, Scope};
use std::path::PathBuf;

impl Scope {
    #[cfg(test)]
    pub(crate) fn temporary_root(&self) -> PathBuf {
        self.directory.path().to_owned()
    }

    pub(crate) fn profile_parent(&self) -> Option<PathBuf> {
        (self.mode == Mode::Normal && self.owns_directory().is_ok())
            .then(|| self.directory.path().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn replaced_session_markers_do_not_authorize_deletion() {
        let parent = tempfile::tempdir().unwrap();
        let directory = tempfile::tempdir_in(parent.path()).unwrap();
        let marker = directory.path().join("session.lock");
        let owner = std::fs::File::create_new(&marker).unwrap();
        owner.try_lock().unwrap();
        let scope = Scope {
            mode: Mode::Normal,
            stamp: iris_base::fs_util::FileStamp::from_file(&owner, &owner.metadata().unwrap())
                .unwrap(),
            owner,
            directory,
        };
        fs::rename(&marker, parent.path().join("old.lock")).unwrap();
        fs::write(&marker, b"someone else").unwrap();
        assert!(scope.finish().is_err());
        assert_eq!(fs::read(&marker).unwrap(), b"someone else");
    }
}
