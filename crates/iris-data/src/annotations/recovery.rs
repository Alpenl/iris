//! An explicit, read-only preview is bound to this profile session and file.
use super::{Collection, Database, DbError, Draft, NOTE_BYTES, NoteId, Result, digest, fs_util};
use std::path::PathBuf;

pub struct Original {
    owner: (u64, u64),
    path: PathBuf,
    stamp: fs_util::FileStamp,
    text: String,
    checkpoint: NoteId,
    available: bool,
}

impl Database<'_> {
    /// Only read the requested body. A damaged entry does not block navigation
    /// to the next one. Revalidate membership before publishing a checkpoint.
    pub fn preview_originals(
        &self,
    ) -> Result<impl ExactSizeIterator<Item = Result<Original>> + '_> {
        Ok(self
            .recoverable_originals()?
            .into_iter()
            .map(|path| Original::read(self, path)))
    }
}

impl Original {
    fn read(db: &Database<'_>, path: PathBuf) -> Result<Self> {
        crate::profile::single_file(&path)?.ok_or(DbError::Stale)?;
        let (text, stamp) =
            fs_util::read_stamped_utf8_bounded(&path, NOTE_BYTES)?.ok_or(DbError::Stale)?;
        fs_util::FileStamp::verify(&path, Some(&stamp)).map_err(|_| DbError::Stale)?;

        // Replaying this exact recovery after a crash or from another window
        // must not create a second draft. Neither the path nor the old note's
        // identity is stored. The new note and its assets keep random IDs.
        let leaf = path.file_name().ok_or(DbError::Invalid)?.as_encoded_bytes();
        let mut hash = digest::Context::new(&digest::SHA256);
        hash.update(b"iris detached original");
        hash.update(&db.profile_id().to_be_bytes());
        hash.update(&(leaf.len() as u64).to_be_bytes());
        hash.update(leaf);
        hash.update(text.as_bytes());
        let mut id = [0; 16];
        id.copy_from_slice(&hash.finish().as_ref()[..16]);
        let checkpoint = NoteId(id);
        let available = db.get(Collection::NoteDrafts, &checkpoint.key())?.is_none();
        Ok(Self {
            owner: (db.profile_id(), db.session_id()),
            path,
            stamp,
            text,
            checkpoint,
            available,
        })
    }

    crate::getters! {
        pub fn markdown(&self) -> &str { &self.text }
        pub fn available(&self) -> bool { self.available }
    }

    /// A concurrent confirmation must fail closed, even when the other draft
    /// has already been saved. Ordinary editor checkpoints can still fork.
    pub fn restore(&self, db: &mut Database<'_>, allowed: impl FnOnce() -> bool) -> Result<Draft> {
        if self.owner != (db.profile_id(), db.session_id()) {
            return Err(DbError::Stale);
        }
        if !self.available {
            return Err(DbError::Conflict);
        }
        let verify = || {
            fs_util::FileStamp::verify(&self.path, Some(&self.stamp)).map_err(|_| DbError::Stale)
        };
        verify()?;
        let mut draft = db.recover_original(&self.path)?;
        if draft.markdown != self.text {
            return Err(DbError::Stale);
        }
        draft.write_checkpoint(db, self.checkpoint, None, || {
            verify()?;
            allowed().then_some(()).ok_or(DbError::Stale)
        })?;
        Ok(draft)
    }
}
