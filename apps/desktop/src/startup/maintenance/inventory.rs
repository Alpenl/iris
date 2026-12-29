//! Creating a backup has no staged database until the user approves it.
//! Show the size of all regular source files. Only iris_data decides which
//! originals are eligible and verifies their contents before publication.
use iris_base::fs_util::{self, FileStamp, new_file::NewFile};
use iris_data::db::{Database, DbError};
use std::{collections::BTreeMap, ffi::OsString, io::ErrorKind, path::Path};

const DATABASE: &str = "library.sqlite3";
type Files = BTreeMap<OsString, FileStamp>;

fn works(parent: &Path) -> Result<Option<Files>, DbError> {
    let path = parent.join("works");
    let meta = match path.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    if !meta.is_dir() || fs_util::is_symlink_or_reparse(&meta) || path.canonicalize()? != path {
        return Err(DbError::Invalid);
    }
    let mut files = Files::new();
    for entry in path.read_dir()? {
        // Same bound as iris_data::backup. Never truncate a preview.
        if files.len() >= 65_536 {
            return Err(DbError::Limit);
        }
        let entry = entry?;
        let stamp = FileStamp::read(&entry.path())?.ok_or(DbError::Stale)?;
        files.insert(entry.file_name(), stamp);
    }
    Ok(Some(files))
}

fn partial(folder: &Path) -> Result<Option<Files>, DbError> {
    for entry in folder.read_dir()? {
        if entry?.file_name() != "works" {
            return Err(DbError::Conflict);
        }
    }
    works(folder)
}

pub(super) struct Inventory {
    destination: NewFile,
    missing: Option<NewFile>,
    files: Option<Files>,
    present: Option<Files>,
    revision: u64,
    pub details: String,
}

// Listing an entire history can exceed the database's single-query budget.
// Never block the streaming backup in that case, or report a partial count.
fn count(total: Result<usize, DbError>) -> Result<String, DbError> {
    match total {
        Ok(n) => Ok(n.to_string()),
        Err(DbError::Limit) => Ok("unknown".to_string()),
        Err(error) => Err(error),
    }
}

impl Inventory {
    pub fn inspect(db: &Database<'_>, folder: &Path) -> Result<Self, DbError> {
        let destination = NewFile::selected(&folder.join(DATABASE))?;
        let revision = db.revision()?;
        let root = db.profile().root()?;
        let database = FileStamp::read(&root.join(DATABASE))?.ok_or(DbError::Stale)?;
        let files = works(root)?;
        let present = partial(folder)?;
        for (name, copy) in present.iter().flatten() {
            let original = files.as_ref().and_then(|entries| entries.get(name));
            if original.map(FileStamp::len) != Some(copy.len()) {
                return Err(DbError::Conflict);
            }
        }
        // A retry can start with an empty works/ left by an interrupted
        // transfer. Pin it through one still-missing leaf. An identical
        // empty listing alone cannot prove directory identity.
        let missing = if let (Some(files), Some(present)) = (&files, &present) {
            files
                .keys()
                .find(|name| !present.contains_key(*name))
                .map(|name| NewFile::selected(&folder.join("works").join(name)))
                .transpose()?
        } else {
            None
        };
        let source_bytes = files
            .iter()
            .flatten()
            .try_fold(database.len(), |size, (_, file)| {
                size.checked_add(file.len()).ok_or(DbError::Limit)
            })?;
        let notes = count(db.search_notes("").and_then(|list| {
            if !list.unavailable.is_empty() || list.damaged_index_rows > 0 {
                return Err(DbError::Corrupt);
            }
            Ok(list.matches.len())
        }))?;
        let drafts = count(db.drafts().and_then(|list| {
            if list.damaged_rows > 0 {
                return Err(DbError::Corrupt);
            }
            Ok(list.open.len())
        }))?;
        let total = files.as_ref().map_or(0, Files::len);
        let details = format!(
            "revision={revision} notes={notes} drafts={drafts} source_bytes={source_bytes} files={total}"
        );
        // At least the SQLite image must fit. Loose files are not all
        // publishable and partial backups may contain reusable copies.
        destination.check_space(database.len())?;
        Ok(Self {
            destination,
            missing,
            files,
            present,
            revision,
            details,
        })
    }

    pub fn verify(&self, db: &Database<'_>, folder: &Path) -> Result<(), DbError> {
        self.destination.check().map_err(|_| DbError::Stale)?;
        if let Some(selected) = &self.missing {
            selected.check().map_err(|_| DbError::Stale)?;
        }
        if self.revision != db.revision()?
            || self.files != works(db.profile().root()?)?
            || self.present != partial(folder)?
        {
            return Err(DbError::Stale);
        }
        Ok(())
    }
}
