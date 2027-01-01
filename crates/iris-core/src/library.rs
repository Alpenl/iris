//! Content identity and library rules. Locations never grant access.
use crate::resource::ResourceId;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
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
        let mut version = [0u8; 24];
        version[..8].copy_from_slice(&size.to_le_bytes());
        version[8..].copy_from_slice(&modified_ns.to_le_bytes());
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

#[derive(Clone, Default)]
struct LibraryIndex {
    local_paths: HashMap<PathBuf, ContentId>,
    remote_keys: HashMap<(u64, u64, u64), ContentId>,
    max_last_opened: u64,
    offline_local_count: usize,
}

impl LibraryIndex {
    fn update(&mut self, id: ContentId, entry: &Entry, add: bool) {
        if add && let Some(opened) = entry.last_opened {
            self.max_last_opened = self.max_last_opened.max(opened);
        }
        match &entry.location {
            Location::Local(f) if entry.available => {
                if add {
                    self.local_paths.insert(f.path.clone(), id);
                } else if self.local_paths.get(&f.path) == Some(&id) {
                    self.local_paths.remove(&f.path);
                }
            }
            Location::Local(_) => {
                self.offline_local_count =
                    self.offline_local_count
                        .wrapping_add_signed(if add { 1 } else { -1 });
            }
            &Location::Remote {
                source,
                account,
                object,
            } => {
                let key = (source, account, object);
                if add {
                    self.remote_keys.insert(key, id);
                } else if self.remote_keys.get(&key) == Some(&id) {
                    self.remote_keys.remove(&key);
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct Library {
    profile: ProfileId,
    rows: Vec<Entry>,
    idx: LibraryIndex,
    undo: Option<Vec<(ContentId, Option<Entry>)>>,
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
    /// Validate one entry's standalone invariants (same rules as [`Self::restore`],
    /// excluding cross-row uniqueness checks).
    pub fn is_valid_entry(profile: ProfileId, row: &Entry) -> bool {
        if row.key.profile != profile || row.key.content.0 == 0 {
            return false;
        }
        match &row.location {
            Location::Local(file) => title(&file.path).ok().as_deref() == Some(row.title.as_str()),
            Location::Remote { .. } => !row.title.trim().is_empty(),
        }
    }

    pub fn restore(
        profile: ProfileId,
        rows: impl IntoIterator<Item = Entry>,
    ) -> Result<Self, LibraryError> {
        let mut collected: Vec<Entry> = rows.into_iter().collect();
        collected.sort_unstable_by_key(|r| r.key.content);
        let mut result = Self {
            profile,
            rows: Vec::with_capacity(collected.len()),
            idx: LibraryIndex {
                local_paths: HashMap::with_capacity(collected.len()),
                ..LibraryIndex::default()
            },
            undo: None,
        };
        let mut prev_id = ContentId(0);
        for row in collected {
            let duplicate = match &row.location {
                Location::Local(f) => row.available && result.idx.local_paths.contains_key(&f.path),
                &Location::Remote {
                    source,
                    account,
                    object,
                } => result
                    .idx
                    .remote_keys
                    .contains_key(&(source, account, object)),
            };
            if !Self::is_valid_entry(profile, &row) || row.key.content == prev_id || duplicate {
                return Err(LibraryError::Invalid);
            }
            prev_id = row.key.content;
            result.idx.update(prev_id, &row, true);
            result.rows.push(row);
        }
        Ok(result)
    }

    #[inline]
    fn find_idx(&self, id: ContentId) -> Result<usize, usize> {
        if let Some(guess) =
            id.0.checked_sub(1)
                .and_then(|i| usize::try_from(i).ok())
                .filter(|&i| self.rows.get(i).is_some_and(|r| r.key.content == id))
        {
            return Ok(guess);
        }
        self.rows.binary_search_by_key(&id, |r| r.key.content)
    }

    fn replace_row(&mut self, id: ContentId, next: Option<Entry>) -> Option<Entry> {
        let old = match (self.find_idx(id), next) {
            (Ok(i), Some(entry)) => {
                self.idx.update(id, &self.rows[i], false);
                self.idx.update(id, &entry, true);
                Some(std::mem::replace(&mut self.rows[i], entry))
            }
            (Ok(i), None) => {
                let prev = self.rows.remove(i);
                self.idx.update(id, &prev, false);
                Some(prev)
            }
            (Err(ins), Some(entry)) => {
                self.idx.update(id, &entry, true);
                self.rows.insert(ins, entry);
                None
            }
            (Err(_), None) => None,
        };
        if let Some(undo) = &mut self.undo {
            undo.push((id, old.clone()));
        }
        old
    }

    fn rollback(&mut self, undo: Vec<(ContentId, Option<Entry>)>, prev_max_opened: u64) {
        for (id, original) in undo.into_iter().rev() {
            self.replace_row(id, original);
        }
        self.idx.max_last_opened = prev_max_opened;
    }

    /// Run `edit` in place and then `commit` with only the IDs whose row value
    /// changed. Rolls back every in-memory mutation if either closure fails.
    pub fn try_update<T, E>(
        &mut self,
        edit: impl FnOnce(&mut Self) -> Result<T, E>,
        commit: impl FnOnce(&Self, &[ContentId]) -> Result<(), E>,
    ) -> Result<T, E> {
        let prev_max_opened = self.idx.max_last_opened;
        self.undo = Some(Vec::new());
        let edit_result = edit(self);
        let undo = self.undo.take().unwrap_or_default();
        let value = match edit_result {
            Ok(value) => value,
            Err(err) => {
                self.rollback(undo, prev_max_opened);
                return Err(err);
            }
        };
        let (mut seen, mut changed) = (
            HashSet::with_capacity(undo.len()),
            Vec::with_capacity(undo.len()),
        );
        for (id, original) in &undo {
            if seen.insert(*id) && self.get_by_id(*id) != original.as_ref() {
                changed.push(*id);
            }
        }
        changed.sort_unstable();
        if let Err(err) = commit(self, &changed) {
            self.rollback(undo, prev_max_opened);
            return Err(err);
        }
        Ok(value)
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.rows.iter()
    }
    #[inline]
    pub fn get(&self, key: MediaKey) -> Option<&Entry> {
        self.get_by_id(key.content).filter(|entry| entry.key == key)
    }
    #[inline]
    pub fn get_by_id(&self, id: ContentId) -> Option<&Entry> {
        self.find_idx(id).ok().map(|idx| &self.rows[idx])
    }

    /// O(1) lookup for the currently available local entry at `path`.
    pub fn local_by_path(&self, path: &Path) -> Option<&Entry> {
        self.get_by_id(*self.idx.local_paths.get(path)?)
    }

    fn last_id(&self) -> u64 {
        self.rows.last().map_or(0, |row| row.key.content.0)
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

    fn next_content_id(&self) -> Result<ContentId, LibraryError> {
        self.last_id()
            .checked_add(1)
            .map(ContentId)
            .ok_or(LibraryError::Exhausted)
    }

    fn make_entry(
        &self,
        content: ContentId,
        revision: u64,
        location: Location,
        title: String,
    ) -> Entry {
        Entry {
            key: MediaKey {
                profile: self.profile,
                content,
                revision: ContentRevision(revision),
            },
            location,
            title,
            available: true,
            favorite: false,
            bookmarked: false,
            last_opened: None,
        }
    }

    fn insert_new_local(
        &mut self,
        file: LocalFile,
        name: String,
    ) -> Result<MediaKey, LibraryError> {
        let content = self.next_content_id()?;
        let entry = self.make_entry(content, 1, Location::Local(file), name);
        let key = entry.key;
        self.replace_row(content, Some(entry));
        Ok(key)
    }

    fn refreshed_local(existing: &Entry, mut file: LocalFile, name: String) -> Entry {
        file.captured = file.captured.or_else(|| existing.captured());
        Entry {
            location: Location::Local(file),
            title: name,
            available: true,
            ..existing.clone()
        }
    }

    /// Add or refresh the one file the user pointed at. Nothing is learned
    /// about its neighbors, so their rows stay as they are.
    pub fn add(&mut self, file: LocalFile) -> Result<MediaKey, LibraryError> {
        let name = title(&file.path)?;
        if self.idx.offline_local_count == 0 {
            if let Some(&id) = self.idx.local_paths.get(&file.path) {
                let row = self.get_by_id(id).expect("indexed row");
                if matches!(
                    &row.location,
                    Location::Local(old) if old.object == file.object && old.digest == file.digest
                ) {
                    let updated = Self::refreshed_local(row, file, name);
                    let key = updated.key;
                    if updated != *row {
                        self.replace_row(id, Some(updated));
                    }
                    return Ok(key);
                }
                self.next_content_id()?;
                let offline = Entry {
                    available: false,
                    ..row.clone()
                };
                self.replace_row(id, Some(offline));
            }
            return self.insert_new_local(file, name);
        }
        let path = file.path.clone();
        self.observe(BTreeMap::from([(path.clone(), (name, file))]), |p| {
            p == path
        })?;
        self.local_by_path(&path)
            .map(|row| row.key)
            .ok_or(LibraryError::Missing)
    }

    /// `listed` tells which places these observations describe completely.
    fn observe(
        &mut self,
        mut incoming: BTreeMap<PathBuf, (String, LocalFile)>,
        listed: impl Fn(&Path) -> bool,
    ) -> Result<(), LibraryError> {
        let (mut updates, mut missing) = (Vec::new(), Vec::new());
        let (mut candidates, mut observed) = (BTreeMap::new(), BTreeSet::new());
        for row in &self.rows {
            let id = row.key.content;
            let Location::Local(old) = &row.location else {
                continue;
            };
            if row.available && !listed(&old.path) {
                if let Some(object) = old.object {
                    observed.insert((object, old.digest));
                }
                continue;
            }
            if let Some((_, new)) = incoming.get(&old.path)
                && new.object == old.object
                && new.digest == old.digest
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
                        .and_modify(|slot| *slot = None)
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
            let id = match file
                .object
                .and_then(|o| candidates.remove(&(o, file.digest)).flatten())
            {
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
            let row = Entry {
                available: false,
                ..self.get_by_id(id).expect("missing row").clone()
            };
            self.replace_row(id, Some(row));
        }
        for (content, name, file) in updates {
            let next_row = match self.get_by_id(content) {
                Some(existing) => {
                    let row = Self::refreshed_local(existing, file, name);
                    if row == *existing {
                        continue;
                    }
                    row
                }
                None => self.make_entry(content, 1, Location::Local(file), name),
            };
            self.replace_row(content, Some(next_row));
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
        if self.idx.local_paths.contains_key(&file.path) {
            return Err(LibraryError::Occupied);
        }
        Ok(())
    }

    pub fn relink(&mut self, key: MediaKey, file: LocalFile) -> Result<(), LibraryError> {
        self.check_relink(key, &file)?;
        let name = title(&file.path)?;
        let updated = Self::refreshed_local(
            self.get_by_id(key.content).expect("checked row"),
            file,
            name,
        );
        self.replace_row(key.content, Some(updated));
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
        let revision = ContentRevision(id.revision);
        if let Some(&content) = self
            .idx
            .remote_keys
            .get(&(id.source, id.account, id.object))
        {
            let existing = self.get_by_id(content).expect("indexed remote row");
            let row = Entry {
                key: MediaKey {
                    revision,
                    ..existing.key
                },
                title,
                available: true,
                ..existing.clone()
            };
            let key = row.key;
            if row != *existing {
                self.replace_row(content, Some(row));
            }
            return Ok(key);
        }
        let content = self.next_content_id()?;
        let loc = Location::Remote {
            source: id.source,
            account: id.account,
            object: id.object,
        };
        let entry = self.make_entry(content, id.revision, loc, title);
        let key = entry.key;
        self.replace_row(content, Some(entry));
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
            source, account, ..
        } = old.location
        else {
            return Err(LibraryError::Mismatch);
        };
        if new_id.profile != self.profile.0
            || new_id.account != account
            || new_id.source != source
            || new_id.object == 0
            || new_id.revision == 0
            || title.as_deref().is_some_and(|n| n.trim().is_empty())
        {
            return Err(LibraryError::Invalid);
        }
        if self
            .idx
            .remote_keys
            .get(&(source, account, new_id.object))
            .is_some_and(|&other| other != key.content)
        {
            return Err(LibraryError::Occupied);
        }
        let next_rev = if new_id.revision > key.revision.0 {
            new_id.revision
        } else {
            key.revision
                .0
                .checked_add(1)
                .ok_or(LibraryError::Exhausted)?
        };
        let row = Entry {
            key: MediaKey {
                revision: ContentRevision(next_rev),
                ..old.key
            },
            location: Location::Remote {
                source,
                account,
                object: new_id.object,
            },
            title: title.unwrap_or_else(|| old.title.clone()),
            available: true,
            ..old.clone()
        };
        let updated_key = row.key;
        self.replace_row(key.content, Some(row));
        Ok(updated_key)
    }

    pub fn mark(&mut self, key: MediaKey, mark: Mark) -> Result<(), LibraryError> {
        let sequence = matches!(mark, Mark::Opened)
            .then(|| {
                self.idx
                    .max_last_opened
                    .checked_add(1)
                    .ok_or(LibraryError::Exhausted)
            })
            .transpose()?;
        let existing = self.get(key).ok_or(LibraryError::Stale)?;
        let mut updated = existing.clone();
        match mark {
            Mark::Favorite(v) if updated.favorite == v => return Ok(()),
            Mark::Favorite(v) => updated.favorite = v,
            Mark::Bookmarked(v) if updated.bookmarked == v => return Ok(()),
            Mark::Bookmarked(v) => updated.bookmarked = v,
            Mark::Opened if !updated.available => return Err(LibraryError::Missing),
            Mark::Opened => updated.last_opened = sequence,
        }
        self.replace_row(key.content, Some(updated));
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
        let query_trimmed = query.trim();
        let query_lower = if query_trimmed.is_ascii() {
            query_trimmed.to_ascii_lowercase()
        } else {
            query_trimmed.to_lowercase()
        };
        let has_uni = !query_lower.is_ascii()
            && query_lower
                .chars()
                .any(|c| !c.is_ascii() && (c.is_lowercase() || c == '\u{0307}'));
        let has_alpha = query_lower.as_bytes().iter().any(u8::is_ascii_alphabetic);
        let check_ik = query_lower.bytes().any(|b| matches!(b, b'i' | b'k'));
        let (mut anchor, mut scratch) = (query_lower.len().saturating_sub(1), String::new());
        let mut rows: Vec<&Entry> = self
            .entries()
            .filter(|row| {
                let in_scope = match (&scope, &row.location) {
                    (Scope::Local, Location::Local(_)) => true,
                    (Scope::Directory(dir), Location::Local(f)) => f.path.parent() == Some(*dir),
                    (
                        Scope::Remote { source, account },
                        Location::Remote {
                            source: s,
                            account: a,
                            ..
                        },
                    ) => source == s && account == a,
                    _ => false,
                };
                let ok_filter = match filter {
                    Filter::All => true,
                    Filter::Available => row.available,
                    Filter::Missing => !row.available,
                    Filter::Favorites => row.favorite,
                    Filter::Bookmarks => row.bookmarked,
                    Filter::Recent => row.last_opened.is_some(),
                };
                if !in_scope || !ok_filter {
                    return false;
                }
                if query_lower.is_empty() {
                    return true;
                }
                if has_uni && row.title.is_ascii() {
                    return false;
                }
                contains_adaptive(&row.title, &query_lower, has_uni || !has_alpha, &mut anchor)
                    || (!row.title.is_ascii()
                        && (has_uni || (check_ik && row.title.contains(['İ', 'K'])))
                        && {
                            scratch.clear();
                            scratch.push_str(&row.title.to_lowercase());
                            scratch.contains(&query_lower)
                        })
            })
            .collect();
        let order = |value: Ordering| if descending { value.reverse() } else { value };
        let tie = |l: &Entry, r: &Entry| {
            order(natural_ci_titles(&l.title, &r.title)).then_with(|| l.key.cmp(&r.key))
        };
        match sort {
            Sort::Name => rows.sort_unstable_by(|l, r| tie(l, r)),
            Sort::Captured => rows.sort_unstable_by(|l, r| {
                optional(l.captured(), r.captured(), order).then_with(|| tie(l, r))
            }),
            Sort::Recent => rows.sort_unstable_by(|l, r| {
                optional(l.last_opened, r.last_opened, order).then_with(|| tie(l, r))
            }),
        }
        rows
    }
}

#[inline]
fn contains_adaptive(haystack: &str, needle_lower: &str, exact: bool, anchor: &mut usize) -> bool {
    let (h, n) = (haystack.as_bytes(), needle_lower.as_bytes());
    let Some(last) = h.len().checked_sub(n.len()) else {
        return false;
    };
    if n.is_empty() {
        return true;
    }
    let mut start = 0;
    while start <= last {
        let idx = *anchor;
        let key = n[idx];
        let slice = &h[start + idx..=last + idx];
        let delta = if !exact && key.is_ascii_lowercase() {
            slice.iter().position(|&b| (b | 0x20) == key)
        } else {
            slice.iter().position(|&b| b == key)
        };
        let Some(delta) = delta else {
            return false;
        };
        start += delta;
        let win = &h[start..start + n.len()];
        let mismatch = if exact {
            (win != n).then(|| win.iter().zip(n).position(|(a, b)| a != b).unwrap())
        } else {
            win.iter().zip(n).position(|(&a, &b)| {
                if b.is_ascii_lowercase() {
                    (a | 0x20) != b
                } else {
                    a != b
                }
            })
        };
        let Some(m) = mismatch else {
            return true;
        };
        *anchor = m;
        start += 1;
    }
    false
}

fn optional<T: Ord>(a: Option<T>, b: Option<T>, order: impl Fn(Ordering) -> Ordering) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => order(a.cmp(&b)),
        (a, b) => b.is_some().cmp(&a.is_some()),
    }
}

fn digits(s: &[u8]) -> (&[u8], &[u8]) {
    let end = s.iter().take_while(|n| n.is_ascii_digit()).count();
    let zeros = s[..end].iter().take_while(|&&n| n == b'0').count();
    (&s[zeros..end], &s[end..])
}

/// Compare digit runs without parsing into a finite-width integer, folding case
/// lazily from byte 0 only when comparison reaches a cased non-ASCII scalar.
fn natural_ci_titles(left: &str, right: &str) -> Ordering {
    natural_cmp(left, right, false)
}

fn natural_cmp(orig_left: &str, orig_right: &str, folded: bool) -> Ordering {
    let (mut left, mut right) = (orig_left, orig_right);
    let keep_or_fold = |c: char| {
        if c.is_ascii() {
            Some(c.to_ascii_lowercase())
        } else if folded || c.to_lowercase().eq([c]) {
            Some(c)
        } else {
            None
        }
    };
    loop {
        let (a, b) = (left.as_bytes(), right.as_bytes());
        let (Some(&x), Some(&y)) = (a.first(), b.first()) else {
            return a.len().cmp(&b.len());
        };
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let ((n, ra), (m, rb)) = (digits(a), digits(b));
            let ord = n.len().cmp(&m.len()).then_with(|| n.cmp(m));
            if !ord.is_eq() {
                return ord;
            }
            (left, right) = (&left[a.len() - ra.len()..], &right[b.len() - rb.len()..]);
        } else if x < 0x80 && y < 0x80 {
            let ord = if folded {
                x.cmp(&y)
            } else {
                x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase())
            };
            if !ord.is_eq() {
                return ord;
            }
            (left, right) = (&left[1..], &right[1..]);
        } else {
            let (ca, cb) = (left.chars().next().unwrap(), right.chars().next().unwrap());
            let (Some(fa), Some(fb)) = (keep_or_fold(ca), keep_or_fold(cb)) else {
                return natural_cmp(&orig_left.to_lowercase(), &orig_right.to_lowercase(), true);
            };
            if fa != fb {
                return fa.cmp(&fb);
            }
            (left, right) = (&left[ca.len_utf8()..], &right[cb.len_utf8()..]);
        }
    }
}

#[cfg(test)]
#[path = "library/tests.rs"]
mod tests;
