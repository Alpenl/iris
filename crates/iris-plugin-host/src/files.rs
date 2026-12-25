//! Inert temporary artifacts and host-pinned local media hashing.
//! The only path a guest may name is one its installed manifest lists.
mod artifact;
mod executor;
mod hashing;
pub(crate) mod identity;
mod local;
pub(crate) use artifact::{Artifact, ArtifactCleaner, ArtifactWriter, CleanerQueue, TempRoot};
pub(crate) use executor::{FileExecutor, FileSetup};
pub(crate) use hashing::hash_media;
pub(crate) use local::LocalFiles;

#[cfg(test)]
mod tests;
