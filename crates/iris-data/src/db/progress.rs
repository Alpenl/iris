//! The one transition from an authorized standalone file to an indexed cut.
//! The old playback can still be running. Notify only its live writer after
//! the index, position and recent-list identity have committed together.
use super::{Collection, Database, DbError, Record, from_sql_int};
use iris_base::{fs_util::FileStamp, text::hex_encode};
use iris_core::{
    history::{decode_progress, progress_key},
    library::{ContentId, ContentRevision, Library, MediaKey, ProfileId},
};
use rusqlite::{OptionalExtension, params};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, OnceLock, Weak},
};

/// The revision belongs to the handle verified before playback. Never
/// reopen a path on the writer to guess which file was actually played.
#[derive(Clone, Copy)]
pub struct RecentFile<'a> {
    pub path: &'a str,
    pub version: [u8; 32],
    pub time: u64,
}

#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Recent {
    pub path: String,
    pub media: String,
    pub version: String,
    pub progress: Option<Vec<u8>>,
}

impl Recent {
    pub fn media_key(&self) -> Option<MediaKey> {
        let mut parts = self.media.split('/');
        let media = MediaKey {
            profile: ProfileId(parts.next()?.parse().ok()?),
            content: ContentId(parts.next()?.parse().ok()?),
            revision: ContentRevision(parts.next()?.parse().ok()?),
        };
        (media.content.0 != 0 && progress_key(media).strip_prefix("progress/") == Some(&self.media))
            .then_some(media)
    }

    pub fn matches(&self, media: MediaKey, stamp: FileStamp) -> bool {
        let version = stamp.revision_key();
        self.version == hex_encode(&version)
            && self.media_key() == Some(media)
            && (!media.is_loose() || MediaKey::loose(media.profile, &self.path, version) == media)
    }
}

// recent/ + 20-digit time + / + 32-byte hex version + /
pub(super) const RECENT_PREFIX: usize = 7 + 20 + 1 + 64 + 1;

pub(super) fn recent_key(media: &str, time: u64, version: &[u8; 32]) -> String {
    format!("recent/{time:020}/{}/{media}", hex_encode(version))
}

pub(super) fn recent_parts(key: &str) -> Option<(u64, &str, &str)> {
    let (time, tail) = key.strip_prefix("recent/")?.split_once('/')?;
    let (version, media) = tail.split_once('/')?;
    if time.len() != 20
        || !time.bytes().all(|c| c.is_ascii_digit())
        || version.len() != 64
        || !version
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        || media.is_empty()
    {
        return None;
    }
    Some((time.parse().ok()?, version, media))
}

#[derive(Clone, Default)]
pub struct OpenFile(Arc<OnceLock<Binding>>);

#[derive(Clone, Copy)]
enum Binding {
    Indexed {
        media: MediaKey,
        revision: Option<(u64, u64)>,
    },
    Conflict,
}

impl OpenFile {
    pub fn indexed(&self) -> Option<MediaKey> {
        match self.0.get()? {
            Binding::Indexed { media, .. } => Some(*media),
            Binding::Conflict => None,
        }
    }

    pub fn blocked(&self) -> bool {
        matches!(self.0.get(), Some(Binding::Conflict))
    }

    /// The first save after a move still carries the pre-index revision.
    /// No other revision is rebased, so concurrent edits still conflict.
    pub fn expected(&self, expected: Option<u64>) -> Option<u64> {
        match self.0.get() {
            Some(Binding::Indexed {
                revision: Some((prior, next)),
                ..
            }) if expected == Some(*prior) => Some(*next),
            _ => expected,
        }
    }
}

#[derive(Default)]
pub(super) struct OpenFiles(HashMap<MediaKey, Weak<OnceLock<Binding>>>);

pub(super) struct Move {
    pub collection: Collection,
    pub from: String,
    pub to: String,
    pub revision: u64,
    pub path: Option<Vec<u8>>,
}

#[derive(Default)]
pub(crate) struct Positions {
    pub(super) moves: Vec<Move>,
    active: Vec<(OpenFile, MediaKey, Option<u64>, bool)>,
}

impl Positions {
    pub(crate) fn empty(&self) -> bool {
        self.moves.is_empty()
    }

    pub(crate) fn committed(self, revision: u64) {
        for (file, media, old, occupied) in self.active {
            let binding = if occupied {
                Binding::Conflict
            } else {
                Binding::Indexed {
                    media,
                    revision: old.map(|r| (r, revision)),
                }
            };
            let _ = file.0.set(binding);
        }
    }
}

impl Database<'_> {
    /// Called on the profile writer alongside the first read of this row.
    pub(crate) fn watch_open_file(
        &mut self,
        media: MediaKey,
        file: &OpenFile,
    ) -> Result<(), DbError> {
        if !media.is_loose() || media.profile.0 != self.profile_id() {
            return Err(DbError::Invalid);
        }
        self.open_files.0.retain(|_, weak| weak.strong_count() != 0);
        self.open_files.0.insert(media, Arc::downgrade(&file.0));
        Ok(())
    }

    pub(crate) fn positions(
        &self,
        library: &Library,
        files: &[(PathBuf, FileStamp)],
    ) -> Result<Positions, DbError> {
        let mut positions = Positions::default();
        if files.is_empty() {
            return Ok(positions);
        }
        let mut lookup = self
            .conn
            .prepare_cached("SELECT revision, value FROM records WHERE collection=?1 AND key=?2")?;
        let mut recent = HashMap::new();
        for (key, record) in self.list(Collection::Queue, "recent/")? {
            if let Some((time, _, media)) = recent_parts(&key)
                && recent
                    .insert(media.to_owned(), (key, record.revision, time, record.value))
                    .is_some()
            {
                return Err(DbError::Corrupt);
            }
        }
        if recent.is_empty()
            && self.open_files.0.is_empty()
            && self.count_prefix(Collection::Progress, "progress/")? == 0
        {
            return Ok(positions);
        }
        let mut read = |key: &str| -> Result<Option<Record>, DbError> {
            let row = lookup
                .query_row(params![Collection::Progress as i64, key], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            row.map(|(r, value)| {
                Ok(Record {
                    revision: from_sql_int(r)?,
                    value,
                })
            })
            .transpose()
        };
        for (path, stamp) in files {
            let (Some(entry), Some(name)) = (library.local_by_path(path), path.to_str()) else {
                continue;
            };
            let version = stamp.revision_key();
            let loose = MediaKey::loose(ProfileId(self.profile_id()), name, version);
            let live = self
                .open_files
                .0
                .get(&loose)
                .and_then(Weak::upgrade)
                .filter(|link| link.get().is_none());
            let from = progress_key(loose);
            let to = progress_key(entry.key);
            let old = from.trim_start_matches("progress/");
            let new = to.trim_start_matches("progress/");
            // Rescanning a verified rename also moves its recent button,
            // even when progress was explicitly cleared.
            if let Some((key, revision, time, previous)) =
                recent.remove(new).or_else(|| recent.remove(old))
            {
                let current = recent_key(new, time, &version);
                if key != current || previous != name.as_bytes() {
                    positions.moves.push(Move {
                        collection: Collection::Queue,
                        to: current,
                        from: key,
                        revision,
                        path: Some(name.as_bytes().to_vec()),
                    });
                }
            }
            let source = read(&from)?;
            if live.is_none() && source.is_none() {
                continue;
            }
            let occupied = read(&to)?.is_some();
            if let Some(slot) = live {
                positions.active.push((
                    OpenFile(slot),
                    entry.key,
                    source.as_ref().map(|r| r.revision),
                    occupied,
                ));
            }
            if occupied {
                continue;
            }
            if let Some(record) = source {
                decode_progress(&record.value).ok_or(DbError::Corrupt)?;
                positions.moves.push(Move {
                    collection: Collection::Progress,
                    from,
                    to,
                    revision: record.revision,
                    path: None,
                });
            }
        }
        Ok(positions)
    }
}
