//! Headless media core: viewport sessions, semantic commands and state,
//! coordinate geometry, input policy, folder scanning, photo metadata,
//! unified media URIs, credential vault, catalog & play queue,
//! keymaps, settings, and URI-keyed records. No GPUI or native windowing types.

pub use iris_base::{bounded_json, fs_util, semver, text};

pub mod archive;
mod audio_container;
pub mod audio_cover;
pub mod backup;
pub mod bookmarks;
pub mod catalog;
pub mod document;
mod export;
pub mod geometry;
pub mod input;
pub mod keymap;
pub mod library;
pub mod locale;
pub mod logging;
pub mod lyrics;
pub mod media_uri;
pub mod ownership;
pub mod photo;
pub mod player;
pub mod playlist;
pub mod plugin_ids;
pub mod portable_import;
pub mod preset;
pub mod profile_restore;
pub mod safe_mode;
pub mod settings;
pub mod store;
pub mod vault;
pub mod write_guard;

#[cfg(test)]
mod test_util;
