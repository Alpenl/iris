//! Content identity and library rules. Locations never grant access.
use crate::resource::ResourceId;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProfileId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentRevision(pub u64);

/// Time links and annotations refer to a particular cut in one profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MediaKey {
    pub profile: ProfileId,
    pub content: ContentId,
    pub revision: ContentRevision,
}

/// Library identities count up from one and never reach this bit.
const LOOSE: u64 = 1 << 63;

impl MediaKey {
    /// A local file outside the library, known by its place and version. It
    /// carries playback progress only. Annotations need a verified entry.
    pub fn loose(profile: ProfileId, path: &str, size: u64, modified_ns: u128) -> Self {
        // FNV-1a. The result is stored, so it must not change between builds.
        let hash = |bytes: &[u8]| {
            bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
            })
        };
        let mut version = size.to_le_bytes().to_vec();
        version.extend(modified_ns.to_le_bytes());
        Self {
            profile,
            content: ContentId(hash(path.as_bytes()) | LOOSE),
            revision: ContentRevision(hash(&version)),
        }
    }

    pub fn is_loose(self) -> bool {
        self.content.0 & LOOSE != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryError {
    Invalid,
    Exhausted,
    Stale,
    Missing,
    NotMissing,
    Mismatch,
    Occupied,
}

/// Observations supplied by a reader of an already-authorized file.
#[derive(Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub path: PathBuf,
    pub object: Option<(u64, u64)>,
    pub digest: [u8; 32],
    /// Unix seconds supplied by a metadata reader. A filesystem modification
    /// time is not a substitute for a missing capture date.
    pub captured: Option<i64>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Location {
    Local(LocalFile),
    Remote {
        source: u64,
        account: u64,
        object: u64,
    },
}

#[derive(Clone, PartialEq, Eq)]
pub struct Entry {
    pub key: MediaKey,
    pub location: Location,
    pub title: String,
    pub available: bool,
    pub favorite: bool,
    pub bookmarked: bool,
    pub last_opened: Option<u64>,
}

impl Entry {
    fn new(key: MediaKey, location: Location, title: String) -> Self {
        Self {
            key,
            location,
            title,
            available: true,
            favorite: false,
            bookmarked: false,
            last_opened: None,
        }
    }

    pub fn captured(&self) -> Option<i64> {
        match &self.location {
            Location::Local(file) => file.captured,
            Location::Remote { .. } => None,
        }
    }
}

pub enum Mark {
    Favorite(bool),
    Bookmarked(bool),
    Opened,
}

pub enum Scope<'a> {
    Local,
    Directory(&'a Path),
    Remote { source: u64, account: u64 },
}

pub enum Filter {
    All,
    Available,
    Missing,
    Favorites,
    Bookmarks,
    Recent,
}

pub enum Sort {
    Name,
    Captured,
    Recent,
}

#[derive(Clone)]
pub struct Library {
    profile: ProfileId,
    rows: BTreeMap<ContentId, Entry>,
}

fn title(path: &Path) -> Result<String, LibraryError> {
    if path
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(LibraryError::Invalid);
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|s| !s.contains('\0'))
        .map(str::to_owned)
        .ok_or(LibraryError::Invalid)
}

impl Library {
    pub fn restore(
        profile: ProfileId,
        rows: impl IntoIterator<Item = Entry>,
    ) -> Result<Self, LibraryError> {
        let mut result = Self {
            profile,
            rows: BTreeMap::new(),
        };
        let mut active = BTreeSet::new();
        let mut remote = BTreeSet::new();
        for row in rows {
            let valid = match &row.location {
                Location::Local(file) => {
                    title(&file.path)? == row.title
                        && (!row.available || active.insert(file.path.clone()))
                }
                Location::Remote {
                    source,
                    account,
                    object,
                } => !row.title.trim().is_empty() && remote.insert((*source, *account, *object)),
            };
            if !valid
                || row.key.profile != profile
                || row.key.content.0 == 0
                || result.rows.insert(row.key.content, row).is_some()
            {
                return Err(LibraryError::Invalid);
            }
        }
        Ok(result)
    }

    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.rows.values()
    }

    pub fn get(&self, key: MediaKey) -> Option<&Entry> {
        self.rows.get(&key.content).filter(|entry| entry.key == key)
    }

    fn last_id(&self) -> u64 {
        self.rows.last_key_value().map_or(0, |(id, _)| id.0)
    }

    /// The caller supplies a complete successful listing of one selected
    /// directory. An empty listing disconnects rows without retiring their IDs.
    pub fn rescan(&mut self, directory: &Path, files: Vec<LocalFile>) -> Result<(), LibraryError> {
        self.rescan_directories([(directory.to_owned(), files)])
    }

    /// Observe both ends of a move in the same pass. A still-available
    /// location outside these directories cannot be assumed to have moved.
    pub fn rescan_directories(
        &mut self,
        scans: impl IntoIterator<Item = (PathBuf, Vec<LocalFile>)>,
    ) -> Result<(), LibraryError> {
        let mut incoming = BTreeMap::new();
        let mut selected = BTreeSet::new();
        for (directory, files) in scans {
            for file in files {
                if file.path.parent() != Some(&directory)
                    || incoming
                        .insert(file.path.clone(), (title(&file.path)?, file))
                        .is_some()
                {
                    return Err(LibraryError::Invalid);
                }
            }
            if !selected.insert(directory) {
                return Err(LibraryError::Invalid);
            }
        }
        self.observe(incoming, |path| {
            path.parent().is_some_and(|dir| selected.contains(dir))
        })
    }

    /// Add or refresh the one file the user pointed at. Nothing is learned
    /// about its neighbors, so their rows stay as they are.
    pub fn add(&mut self, file: LocalFile) -> Result<MediaKey, LibraryError> {
        let path = file.path.clone();
        let incoming = BTreeMap::from([(path.clone(), (title(&path)?, file))]);
        self.observe(incoming, |other| other == path)?;
        self.entries()
            .find(|row| {
                row.available
                    && matches!(&row.location, Location::Local(local) if local.path == path)
            })
            .map(|row| row.key)
            .ok_or(LibraryError::Missing)
    }

    /// `listed` tells which places these observations describe completely.
    fn observe(
        &mut self,
        mut incoming: BTreeMap<PathBuf, (String, LocalFile)>,
        listed: impl Fn(&Path) -> bool,
    ) -> Result<(), LibraryError> {
        // First reserve unchanged paths. Then only a unique one-to-one
        // object AND digest match may carry marks across a rename.
        let mut updates = Vec::new();
        let mut missing = Vec::new();
        let mut candidates = BTreeMap::new();
        let mut observed = BTreeSet::new();
        for (&id, row) in &self.rows {
            let Location::Local(old) = &row.location else {
                continue;
            };
            if row.available && !listed(&old.path) {
                if let Some(object) = old.object {
                    observed.insert((object, old.digest));
                }
                continue;
            }
            if incoming
                .get(&old.path)
                .is_some_and(|(_, new)| new.object == old.object && new.digest == old.digest)
            {
                let (name, file) = incoming.remove(&old.path).unwrap();
                if let Some(object) = file.object {
                    observed.insert((object, file.digest));
                }
                updates.push((id, name, file));
            } else {
                if row.available {
                    missing.push(id);
                }
                if let Some(object) = old.object {
                    candidates
                        .entry((object, old.digest))
                        .and_modify(|id| *id = None)
                        .or_insert(Some(id));
                }
            }
        }
        // A remaining observation may also be a new hard link to an
        // unchanged path, even one in another, currently unscanned folder.
        for (_, file) in incoming.values() {
            if let Some(object) = file.object
                && !observed.insert((object, file.digest))
            {
                candidates.remove(&(object, file.digest));
            }
        }
        let mut next = self.last_id();
        for (name, file) in incoming.into_values() {
            let matched = file
                .object
                .and_then(|object| candidates.remove(&(object, file.digest)).flatten());
            let id = match matched {
                Some(id) => id,
                None => {
                    next = next.checked_add(1).ok_or(LibraryError::Exhausted)?;
                    ContentId(next)
                }
            };
            updates.push((id, name, file));
        }
        // No mutation until all inputs and newly allocated identities passed.
        for id in missing {
            self.rows.get_mut(&id).unwrap().available = false;
        }
        for (content, name, mut file) in updates {
            if let Some(row) = self.rows.get_mut(&content) {
                file.captured = file.captured.or_else(|| row.captured());
                row.location = Location::Local(file);
                row.title = name;
                row.available = true;
            } else {
                let key = MediaKey {
                    profile: self.profile,
                    content,
                    revision: ContentRevision(1),
                };
                self.rows
                    .insert(content, Entry::new(key, Location::Local(file), name));
            }
        }
        Ok(())
    }

    /// Explicit user choice can rebind a verified copy on another volume.
    /// An existing live record, even one with identical bytes, is never merged.
    pub fn check_relink(&self, key: MediaKey, file: &LocalFile) -> Result<(), LibraryError> {
        let old = self.get(key).ok_or(LibraryError::Stale)?;
        if old.available {
            return Err(LibraryError::NotMissing);
        }
        if !matches!(&old.location, Location::Local(source) if source.digest == file.digest) {
            return Err(LibraryError::Mismatch);
        }
        if self.entries().any(|row| {
            row.available
                && matches!(&row.location, Location::Local(other) if other.path == file.path)
        }) {
            return Err(LibraryError::Occupied);
        }
        Ok(())
    }

    pub fn relink(&mut self, key: MediaKey, mut file: LocalFile) -> Result<(), LibraryError> {
        self.check_relink(key, &file)?;
        let row = self.rows.get_mut(&key.content).unwrap();
        row.title = title(&file.path)?;
        file.captured = file.captured.or_else(|| row.captured());
        row.location = Location::Local(file);
        row.available = true;
        Ok(())
    }

    /// Representation and delivery URL do not distinguish titles. A changed
    /// revision keeps the favorite. Prior progress and quotes still point at
    /// their original cut and cannot resolve against the new representation.
    pub fn observe_remote(
        &mut self,
        id: ResourceId,
        title: String,
    ) -> Result<MediaKey, LibraryError> {
        if id.profile != self.profile.0 || title.trim().is_empty() {
            return Err(LibraryError::Invalid);
        }
        let location = Location::Remote {
            source: id.source,
            account: id.account,
            object: id.object,
        };
        let revision = ContentRevision(id.revision);
        if let Some(row) = self.rows.values_mut().find(|row| row.location == location) {
            row.key.revision = revision;
            row.title = title;
            row.available = true;
            return Ok(row.key);
        }
        let content = ContentId(
            self.last_id()
                .checked_add(1)
                .ok_or(LibraryError::Exhausted)?,
        );
        let key = MediaKey {
            profile: self.profile,
            content,
            revision,
        };
        self.rows.insert(content, Entry::new(key, location, title));
        Ok(key)
    }

    /// Rebind an existing remote record after a provider object ID or short-link
    /// target rotation. Never merges across profiles, accounts, sources, or
    /// another occupied object; advances `ContentRevision` so prior cut progress
    /// and time markers remain isolated from the new representation.
    pub fn relink_remote(
        &mut self,
        key: MediaKey,
        new_id: ResourceId,
        title: Option<String>,
    ) -> Result<MediaKey, LibraryError> {
        let old = self.get(key).ok_or(LibraryError::Stale)?;
        let Location::Remote {
            source,
            account,
            object,
        } = old.location
        else {
            return Err(LibraryError::Mismatch);
        };
        if new_id.profile != self.profile.0
            || new_id.account != account
            || new_id.source != source
            || new_id.object == 0
            || new_id.revision == 0
        {
            return Err(LibraryError::Invalid);
        }
        if let Some(ref name) = title
            && name.trim().is_empty()
        {
            return Err(LibraryError::Invalid);
        }
        let target_location = Location::Remote {
            source,
            account,
            object: new_id.object,
        };
        if new_id.object != object
            && self
                .rows
                .values()
                .any(|row| row.key.content != key.content && row.location == target_location)
        {
            return Err(LibraryError::Occupied);
        }
        let next_revision = if new_id.revision > key.revision.0 {
            new_id.revision
        } else {
            key.revision
                .0
                .checked_add(1)
                .ok_or(LibraryError::Exhausted)?
        };
        let row = self.rows.get_mut(&key.content).unwrap();
        row.location = target_location;
        row.key.revision = ContentRevision(next_revision);
        row.available = true;
        if let Some(name) = title {
            row.title = name;
        }
        Ok(row.key)
    }

    pub fn mark(&mut self, key: MediaKey, mark: Mark) -> Result<(), LibraryError> {
        let sequence = if matches!(mark, Mark::Opened) {
            Some(
                self.entries()
                    .filter_map(|row| row.last_opened)
                    .max()
                    .unwrap_or(0)
                    .checked_add(1)
                    .ok_or(LibraryError::Exhausted)?,
            )
        } else {
            None
        };
        let row = self
            .rows
            .get_mut(&key.content)
            .filter(|row| row.key == key)
            .ok_or(LibraryError::Stale)?;
        match mark {
            Mark::Favorite(value) => row.favorite = value,
            Mark::Bookmarked(value) => row.bookmarked = value,
            Mark::Opened if !row.available => return Err(LibraryError::Missing),
            Mark::Opened => row.last_opened = sequence,
        }
        Ok(())
    }

    pub fn search(
        &self,
        scope: Scope<'_>,
        query: &str,
        filter: Filter,
        sort: Sort,
        descending: bool,
    ) -> Vec<&Entry> {
        let query = query.trim().to_lowercase();
        let mut rows: Vec<_> = self
            .entries()
            .filter(|entry| match (&scope, &entry.location) {
                (Scope::Local, Location::Local(_)) => true,
                (Scope::Directory(directory), Location::Local(file)) => {
                    file.path.parent() == Some(*directory)
                }
                (
                    Scope::Remote { source, account },
                    Location::Remote {
                        source: s,
                        account: a,
                        ..
                    },
                ) => source == s && account == a,
                _ => false,
            })
            .filter(|entry| match filter {
                Filter::All => true,
                Filter::Available => entry.available,
                Filter::Missing => !entry.available,
                Filter::Favorites => entry.favorite,
                Filter::Bookmarks => entry.bookmarked,
                Filter::Recent => entry.last_opened.is_some(),
            })
            .filter_map(|row| {
                let folded = row.title.to_lowercase();
                folded.contains(&query).then_some((row, folded))
            })
            .collect();
        let order = |value: Ordering| if descending { value.reverse() } else { value };
        rows.sort_unstable_by(|(left, a), (right, b)| {
            let date = match sort {
                Sort::Name => Ordering::Equal,
                Sort::Captured => optional(left.captured(), right.captured(), order),
                Sort::Recent => optional(left.last_opened, right.last_opened, order),
            };
            date.then_with(|| order(natural(a, b)))
                .then_with(|| left.key.cmp(&right.key))
        });
        rows.into_iter().map(|(row, _)| row).collect()
    }
}

fn optional<T: Ord>(a: Option<T>, b: Option<T>, order: impl Fn(Ordering) -> Ordering) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => order(a.cmp(&b)),
        (a, b) => b.is_some().cmp(&a.is_some()),
    }
}

/// Compare digit runs without parsing into a finite-width integer.
fn natural(left: &str, right: &str) -> Ordering {
    let (mut a, mut b) = (left.as_bytes(), right.as_bytes());
    while let (Some(x), Some(y)) = (a.first(), b.first()) {
        if x.is_ascii_digit() && y.is_ascii_digit() {
            fn digits(bytes: &[u8]) -> (&[u8], &[u8]) {
                let end = bytes.iter().take_while(|n| n.is_ascii_digit()).count();
                let zeros = bytes[..end].iter().take_while(|&&n| n == b'0').count();
                (&bytes[zeros..end], &bytes[end..])
            }
            let (n, rest_a) = digits(a);
            let (m, rest_b) = digits(b);
            let number = n.len().cmp(&m.len()).then_with(|| n.cmp(m));
            if !number.is_eq() {
                return number;
            }
            (a, b) = (rest_a, rest_b);
        } else if x == y {
            (a, b) = (&a[1..], &b[1..]);
        } else {
            return x.cmp(y);
        }
    }
    a.len().cmp(&b.len())
}

#[cfg(test)]
#[path = "library/tests.rs"]
mod tests;
