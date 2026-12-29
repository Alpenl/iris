//! One player per window. Only the application can commit a result to its session.
#![forbid(unsafe_code)]

use iris_core::Session;
pub use iris_core::{LoadId, Phase};
use std::path::{Path, PathBuf};

/// The desktop adapter grants a single local input. No path is kept in the UI snapshot.
pub struct OpenRequest {
    id: LoadId,
    path: PathBuf,
}

impl OpenRequest {
    pub fn id(&self) -> LoadId {
        self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Default)]
pub struct Player {
    session: Session,
}

impl Player {
    pub fn phase(&self) -> Phase {
        self.session.phase()
    }

    pub fn open(&mut self, path: PathBuf) -> Option<OpenRequest> {
        Some(OpenRequest {
            id: self.session.begin()?,
            path,
        })
    }

    pub fn failed(&mut self, id: LoadId) -> bool {
        self.session.fail(id)
    }

    /// Revoke deliveries first. The desktop then detaches and releases the backend.
    pub fn close(&mut self) -> bool {
        self.session.close()
    }
}
