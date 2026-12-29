//! Explicit restart fixtures stay separate from launch-owned temporary directories.
mod command;
#[cfg(feature = "devtools")]
mod fixture;
use super::{Mode, Scope};
#[cfg(feature = "devtools")]
pub(crate) use command::{Operation, parse};
#[cfg(feature = "devtools")]
pub(crate) use fixture::Fixture;
use std::path::PathBuf;

impl Scope {
    #[cfg(test)]
    pub(crate) fn temporary_root(&self) -> PathBuf {
        self.directory.path().to_owned()
    }

    #[cfg(feature = "devtools")]
    pub(crate) fn select(
        mut self,
        request: Option<command::Selection>,
        paths: &[PathBuf],
    ) -> Result<Self, &'static str> {
        if let Some(request) = request {
            let Some(fixture) = self.authorize(request, paths) else {
                self.finish()?;
                return Err("temporary profile selection rejected");
            };
            self.fixture = Some(fixture);
        }
        Ok(self)
    }

    #[cfg(feature = "devtools")]
    fn authorize(&self, request: command::Selection, paths: &[PathBuf]) -> Option<Fixture> {
        if self.mode != Mode::Normal || self.owns_directory().is_err() {
            return None;
        }
        let root = self.directory.path().parent()?;
        let fixture = Fixture::select(root, request).ok()?;
        fixture.authorize(paths).ok()?;
        Some(fixture)
    }

    pub(crate) fn profile_parent(&self) -> Option<PathBuf> {
        if self.mode != Mode::Normal || self.owns_directory().is_err() {
            return None;
        }
        #[cfg(feature = "devtools")]
        if let Some(fixture) = &self.fixture {
            return fixture.verify().ok();
        }
        Some(self.directory.path().to_owned())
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
            #[cfg(feature = "devtools")]
            fixture: None,
        };
        fs::rename(&marker, parent.path().join("old.lock")).unwrap();
        fs::write(&marker, b"someone else").unwrap();
        assert!(scope.finish().is_err());
        assert_eq!(fs::read(&marker).unwrap(), b"someone else");
    }
}
