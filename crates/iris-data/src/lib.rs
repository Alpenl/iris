//! Local storage. Only an explicitly selected, writable Next profile may publish data.

pub mod annotations;
pub mod backup;
pub mod config;
pub mod db;
pub mod feedback;
pub mod import;
pub mod library;
pub mod playlist;
mod profile;

pub use iris_core::ProfileMode;
pub use profile::Profile;
