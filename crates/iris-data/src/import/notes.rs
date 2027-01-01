//! Explicit selection of one frozen native note. Preferences are independent:
//! a broken settings.conf must not make the user's original text inaccessible.
//! No path or URL from the Markdown is ever opened.
mod bindings;
use super::{
    ImportError::{
        self, Conflict, Expired, InvalidSource, SourceChanged, TargetChanged, Unavailable,
    },
    Outcome, Status,
    source::{Identity, directory, share},
};
use crate::{
    annotations::{Draft, FRAME_BUDGET, FrameIssue, IMAGE_LIMIT, NoteId, sha, verify_jpeg},
    db::{Database, DbError},
    profile::{ProfileLock, next_session, single_file},
};
use iris_base::fs_util::{self, FileStamp};
use iris_core::{
    annotations::{NOTE_BYTES, NoteTarget, References},
    history::valid_digest,
};
use std::{
    collections::BTreeMap,
    io::ErrorKind,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, ImportError>;

#[derive(PartialEq, Eq)]
enum Frame {
    Missing,
    Damaged(FileStamp),
    Verified(FileStamp),
}

impl Frame {
    fn stamp(&self) -> Option<&FileStamp> {
        match self {
            Self::Missing => None,
            Self::Damaged(s) | Self::Verified(s) => Some(s),
        }
    }
}

#[derive(PartialEq, Eq)]
struct Version {
    source: Identity,
    stem: String,
    lock: FileStamp,
    text: FileStamp,
    original: String,
    images: Option<FileStamp>,
    frames: BTreeMap<String, Frame>,
}

fn checked_child(parent: &Path, name: &str) -> Result<Option<PathBuf>> {
    let child = parent.join(name);
    match child.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Ok(_) if directory(&child)? == child => Ok(Some(child)),
        _ => Err(Unavailable),
    }
}
fn asset_group(stem: &str) -> &'static str {
    if stem == "notes" {
        "notes.attachments"
    } else {
        "media.attachments"
    }
}
fn assets(notes: &Path, stem: &str) -> Result<Option<PathBuf>> {
    let Some(parent) = checked_child(notes, asset_group(stem))? else {
        return Ok(None);
    };
    checked_child(&parent, &sha(stem.as_bytes()))
}
fn verify(path: &Path, expected: Option<&FileStamp>) -> Result<()> {
    if single_file(path).map_err(|_| SourceChanged)?.is_some() != expected.is_some() {
        return Err(SourceChanged);
    }
    FileStamp::verify(path, expected).map_err(|_| SourceChanged)
}

fn read(path: &Path, limit: usize) -> Result<Option<(Vec<u8>, FileStamp)>> {
    if single_file(path).map_err(|_| Unavailable)?.is_none() {
        return Ok(None);
    }
    let (bytes, stamp) = fs_util::read_stamped_file_bounded(path, limit)
        .map_err(|e| match e.kind() {
            ErrorKind::InvalidData => InvalidSource,
            _ => Unavailable,
        })?
        .ok_or(SourceChanged)?;
    FileStamp::verify(path, Some(&stamp)).map_err(|_| SourceChanged)?;
    Ok(Some((bytes, stamp)))
}

struct Snapshot {
    version: Version,
    markdown: String,
    _locks: Vec<ProfileLock>,
}

impl Snapshot {
    fn read(selected: &Path, target: &Path, stem: &str) -> Result<Self> {
        if stem != "notes" && !valid_digest(stem) {
            return Err(InvalidSource);
        }
        let (source, guards) = Identity::acquire(selected, target)?;
        let mut guards = Vec::from(guards);
        let notes = checked_child(&source.root, "notes")?.ok_or(Unavailable)?;
        let (guard, lock) = share(&notes.join(format!("{stem}.lock")))?;
        guards.push(guard);
        let (body, text) =
            read(&notes.join(format!("{stem}.md")), NOTE_BYTES)?.ok_or(Unavailable)?;
        let markdown = String::from_utf8(body).map_err(|_| InvalidSource)?;
        if markdown.contains('\0') {
            return Err(InvalidSource);
        }
        let refs = References::read(&markdown);
        let (mut frames, mut images) = (BTreeMap::new(), None);
        if refs.frames().next().is_some() {
            let folder = assets(&notes, stem)?;
            if let Some(dir) = &folder {
                let (guard, stamp) = share(&dir.join(".lock"))?;
                guards.push(guard);
                images = Some(stamp);
            }
            let mut budget = FRAME_BUDGET;
            for digest in refs.frames() {
                let image = folder
                    .as_deref()
                    .map(|dir| read(&dir.join(format!("{digest}.jpg")), IMAGE_LIMIT))
                    .transpose()?
                    .flatten();
                let frame = match image {
                    Some((bytes, stamp)) => {
                        budget = budget.checked_sub(bytes.len()).ok_or(InvalidSource)?;
                        if verify_jpeg(digest, &bytes).is_ok() {
                            Frame::Verified(stamp)
                        } else {
                            Frame::Damaged(stamp)
                        }
                    }
                    None => Frame::Missing,
                };
                frames.insert(digest.to_owned(), frame);
            }
        }
        let version = Version {
            source,
            stem: stem.to_owned(),
            lock,
            text,
            original: sha(markdown.as_bytes()),
            images,
            frames,
        };
        version.verify()?;
        Ok(Self {
            version,
            markdown,
            _locks: guards,
        })
    }
}

impl Version {
    fn verify(&self) -> Result<()> {
        self.source.verify()?;
        let notes = checked_child(&self.source.root, "notes")?.ok_or(SourceChanged)?;
        verify(&notes.join(format!("{}.lock", self.stem)), Some(&self.lock))?;
        let (bytes, stamp) =
            read(&notes.join(format!("{}.md", self.stem)), NOTE_BYTES)?.ok_or(SourceChanged)?;
        if stamp != self.text || sha(&bytes) != self.original {
            return Err(SourceChanged);
        }
        if self.frames.is_empty() {
            return Ok(());
        }
        let Some(dir) = assets(&notes, &self.stem)? else {
            return self.images.is_none().then_some(()).ok_or(SourceChanged);
        };
        verify(
            &dir.join(".lock"),
            Some(self.images.as_ref().ok_or(SourceChanged)?),
        )?;
        for (digest, frame) in &self.frames {
            verify(&dir.join(format!("{digest}.jpg")), frame.stamp())?;
        }
        Ok(())
    }

    fn ready(&self) -> impl Iterator<Item = (&str, FileStamp)> {
        self.frames
            .iter()
            .filter_map(|(digest, frame)| match frame {
                Frame::Verified(stamp) => Some((digest.as_str(), *stamp)),
                _ => None,
            })
    }

    fn attach(&self, db: &Database<'_>, draft: &Draft) -> Result<()> {
        if self.ready().next().is_none() {
            return Ok(());
        }
        let notes = checked_child(&self.source.root, "notes")?.ok_or(SourceChanged)?;
        let dir = assets(&notes, &self.stem)?.ok_or(SourceChanged)?;
        for (digest, expected) in self.ready() {
            let (bytes, stamp) =
                read(&dir.join(format!("{digest}.jpg")), IMAGE_LIMIT)?.ok_or(SourceChanged)?;
            if expected != stamp || sha(&bytes) != digest {
                return Err(SourceChanged);
            }
            draft.attach(db, digest, &bytes)?;
        }
        Ok(())
    }
}

pub struct Preview {
    transaction: u64,
    session: u64,
    destination: FileStamp,
    version: Version,
    draft: Draft,
    links: bindings::Links,
    issues: Vec<FrameIssue>,
    status: Status,
    write_bytes: u64,
}

/// Resolve against the selected profile's indexed local media. A mismatch
/// keeps the original text and digest without guessing a filename or cut.
pub fn preview(source: &Path, stem: &str, db: &Database<'_>) -> Result<Preview> {
    let destination = db.writable_stamp()?;
    let snapshot = Snapshot::read(source, db.profile().root()?, stem)?;
    let (draft, links) = bindings::resolve(db, &snapshot.version, snapshot.markdown)?;
    let version = snapshot.version;
    let issues = version
        .frames
        .iter()
        .filter_map(|(digest, frame)| match frame {
            Frame::Missing => Some(FrameIssue::Missing(digest.clone())),
            Frame::Damaged(_) => Some(FrameIssue::Damaged(digest.clone())),
            Frame::Verified(_) => None,
        })
        .collect();
    let (status, write_bytes) = compare(db, &version, &draft)?;
    version.verify()?;
    if destination != db.writable_stamp()? {
        return Err(TargetChanged);
    }
    Ok(Preview {
        transaction: next_session()?,
        session: db.session_id(),
        destination,
        version,
        draft,
        links,
        issues,
        status,
        write_bytes,
    })
}

fn compare(db: &Database<'_>, version: &Version, draft: &Draft) -> Result<(Status, u64)> {
    match draft.existing_import(db) {
        Err(DbError::Conflict) => Ok((Status::Conflict, 0)),
        Err(error) => Err(error.into()),
        Ok(false) => {
            let bytes = version.ready().map(|(_, stamp)| stamp.len()).sum::<u64>();
            Ok((Status::Ready, bytes + version.text.len()))
        }
        Ok(true) => {
            let note = db.note(draft.id())?;
            let mut missing = 0;
            for (digest, stamp) in version.ready() {
                if note.frame(db, digest)?.is_none() {
                    missing += stamp.len();
                }
            }
            Ok(if missing == 0 {
                (Status::AlreadyMatches, 0)
            } else {
                (Status::Ready, missing)
            })
        }
    }
}

impl Preview {
    pub fn transaction_id(&self) -> u64 {
        self.transaction
    }
    pub fn source(&self) -> &Path {
        &self.version.source.root
    }
    /// Use db.note(note_id) to compare or export the existing side of a conflict.
    pub fn note_id(&self) -> NoteId {
        self.draft.id()
    }
    pub fn markdown(&self) -> &str {
        &self.draft.markdown
    }
    pub fn target(&self) -> NoteTarget {
        self.draft.target()
    }
    pub fn unmatched(&self) -> bool {
        matches!(self.target(), NoteTarget::Unmatched(_))
    }
    pub fn linked_times(&self) -> usize {
        self.links.linked
    }
    pub fn unresolved_times(&self) -> usize {
        self.links.unresolved
    }
    pub fn copy_of(&self) -> Option<NoteId> {
        self.draft.conflict_of()
    }
    /// Review a separate copy after a conflict. This does not write a
    /// checkpoint or inherit the local document's attachment directory.
    pub fn into_copy(mut self, db: &Database<'_>) -> Result<Self> {
        if self.status != Status::Conflict || self.copy_of().is_some() {
            return Err(Conflict);
        }
        if self.session != db.session_id() || self.destination != db.writable_stamp()? {
            return Err(TargetChanged);
        }
        self.draft.legacy_copy();
        (self.status, self.write_bytes) = compare(db, &self.version, &self.draft)?;
        Ok(self)
    }
    pub fn issues(&self) -> &[FrameIssue] {
        &self.issues
    }
    pub fn status(&self) -> Status {
        self.status
    }
    /// Original Markdown and images only, excluding SQLite and filesystem overhead.
    pub fn write_bytes(&self) -> u64 {
        self.write_bytes
    }

    /// Selected text and referenced images only. Damaged images contribute to
    /// the source size but are not transferred.
    pub fn source_bytes(&self) -> u64 {
        let frames: u64 = self
            .version
            .frames
            .values()
            .filter_map(Frame::stamp)
            .map(FileStamp::len)
            .sum();
        self.version.text.len() + frames
    }

    pub fn cancel(self) {}

    /// Resolve the indexed binding again. The preview never keeps a media
    /// path or URI as evidence of continuing access to that medium.
    pub fn confirm(&mut self, db: &mut Database<'_>) -> Result<(Outcome, NoteId)> {
        let result = self.checked_confirm(db);
        match result {
            Ok(_) => {
                self.status = Status::AlreadyMatches;
                self.destination = db.writable_stamp()?;
            }
            Err(Conflict) => self.status = Status::Conflict,
            Err(_) => self.status = Status::Expired,
        }
        self.write_bytes = 0;
        result
    }

    fn checked_confirm(&self, db: &mut Database<'_>) -> Result<(Outcome, NoteId)> {
        if self.status == Status::Expired {
            return Err(Expired);
        }
        if self.session != db.session_id() || self.destination != db.writable_stamp()? {
            return Err(TargetChanged);
        }
        let stem = &self.version.stem;
        let snap = Snapshot::read(self.source(), db.profile().root()?, stem)?;
        if self.version != snap.version {
            return Err(SourceChanged);
        }
        let (mut draft, links) = bindings::resolve(db, &snap.version, snap.markdown)?;
        if let Some(parent) = self.copy_of() {
            if draft.id() != parent || compare(db, &self.version, &draft)?.0 != Status::Conflict {
                return Err(TargetChanged);
            }
            draft.legacy_copy();
        }
        if draft.target() != self.target()
            || draft.id() != self.note_id()
            || links != self.links
            || draft.markdown != self.draft.markdown
            || compare(db, &self.version, &draft)? != (self.status, self.write_bytes)
        {
            return Err(TargetChanged);
        }
        match self.status {
            Status::AlreadyMatches => return Ok((Outcome::AlreadyMatches, draft.id())),
            Status::Conflict => return Err(Conflict),
            Status::Expired => return Err(Expired),
            Status::Ready => {}
        }
        self.version.attach(db, &draft)?;
        self.version.verify()?;
        if !draft.existing_import(db)? {
            let mut blocked = None;
            draft
                .publish_import(db, self.version.ready().map(|(d, _)| d), || {
                    blocked = self.version.verify().err();
                    blocked.is_none().then_some(()).ok_or(DbError::Stale)
                })
                .map_err(|err| blocked.unwrap_or_else(|| err.into()))?;
        }
        Ok((Outcome::Imported, draft.id()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Profile, ProfileMode};
    use std::fs;

    #[test]
    fn last_source_check_rolls_back_sql_and_retry_reuses_the_published_original() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("old");
        let path = source.join("notes/notes.md");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for name in [
            ".iris-instance.lock",
            ".iris-profile-restore.lock",
            "notes/notes.lock",
        ] {
            fs::write(source.join(name), []).unwrap();
        }
        fs::write(&path, "original").unwrap();
        let profile = Profile::open(temp.path(), ProfileMode::Normal).unwrap();
        let mut db = Database::open(&profile).unwrap();
        let selected = Snapshot::read(&source, profile.root().unwrap(), "notes").unwrap();
        let draft = Draft::legacy_document(&db, "notes", selected.markdown.clone(), None).unwrap();
        let interrupted = draft.publish_import(&mut db, std::iter::empty(), || {
            fs::write(&path, "updated").unwrap();
            assert_eq!(selected.version.verify(), Err(SourceChanged));
            Err(DbError::Stale)
        });
        assert_eq!((interrupted, db.revision()), (Err(DbError::Stale), Ok(0)));
        assert!(db.search_notes("").unwrap().matches.is_empty());
        assert!(db.drafts().unwrap().open.is_empty());
        assert_eq!(db.recoverable_originals().unwrap().len(), 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), "updated");
        drop(selected);
        drop(db);
        drop(profile);
        fs::write(&path, "original").unwrap();
        let profile = Profile::open(temp.path(), ProfileMode::Normal).unwrap();
        let mut db = Database::open_current(&profile).unwrap();
        let mut retry = preview(&source, "notes", &db).unwrap();
        assert_eq!(retry.confirm(&mut db), Ok((Outcome::Imported, draft.id())));
        assert_eq!(db.revision(), Ok(1));
        assert_eq!(db.note(draft.id()).unwrap().markdown(), "original");
        assert!(db.recoverable_originals().unwrap().is_empty());
        assert_eq!(profile.works_dir().unwrap().read_dir().unwrap().count(), 1);
    }
}
