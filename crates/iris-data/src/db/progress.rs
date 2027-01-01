//! The one transition from an authorized standalone file to an indexed cut.
//! The old playback can still be running. Notify only its live writer after
//! the index, position and recent-list identity have committed together.
use super::{Collection, Database, DbError, Record, from_sql_int};
use iris_base::fs_util::FileStamp;
use iris_core::{
    history::{decode_progress, progress_key},
    library::{Library, MediaKey, ProfileId},
};
use rusqlite::{OptionalExtension, params};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, OnceLock, Weak},
};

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
        if files.is_empty()
            || (self.open_files.0.is_empty()
                && self.count_prefix(Collection::Progress, "progress/")? == 0)
        {
            return Ok(positions);
        }
        let mut lookup = self
            .conn
            .prepare_cached("SELECT revision, value FROM records WHERE collection=?1 AND key=?2")?;
        let mut recent = HashMap::new();
        self.for_each_prefix(Collection::Queue, "recent/", |name, revision, _| {
            if let Some(media) = name.splitn(3, '/').nth(2) {
                recent.insert(media.to_owned(), (name.to_owned(), revision));
            }
            Ok(())
        })?;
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
            let loose = MediaKey::loose(ProfileId(self.profile_id()), name, stamp.revision_key());
            let live = self
                .open_files
                .0
                .get(&loose)
                .and_then(Weak::upgrade)
                .filter(|link| link.get().is_none());
            let from = progress_key(loose);
            let source = read(&from)?;
            if live.is_none() && source.is_none() {
                continue;
            }
            let to = progress_key(entry.key);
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
                let old = from.trim_start_matches("progress/");
                let new = to.trim_start_matches("progress/");
                if let Some((name, revision)) = recent.remove(old)
                    && !recent.contains_key(new)
                {
                    let prefix = name.strip_suffix(old).ok_or(DbError::Corrupt)?;
                    positions.moves.push(Move {
                        collection: Collection::Queue,
                        to: format!("{prefix}{new}"),
                        from: name,
                        revision,
                    });
                }
                positions.moves.push(Move {
                    collection: Collection::Progress,
                    from,
                    to,
                    revision: record.revision,
                });
            }
        }
        Ok(positions)
    }
}
