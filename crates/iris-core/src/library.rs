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
    local_paths: HashMap<PathBuf, ContentId>,
    remote_keys: HashMap<(u64, u64, u64), ContentId>,
    max_last_opened: u64,
    offline_local_count: usize,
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
        let iter = rows.into_iter();
        let hint = iter.size_hint().0;
        let mut result = Self {
            profile,
            rows: BTreeMap::new(),
            local_paths: HashMap::with_capacity(hint),
            remote_keys: HashMap::new(),
            max_last_opened: 0,
            offline_local_count: 0,
            undo: None,
        };
        for row in iter {
            let duplicate = match &row.location {
                Location::Local(f) => row.available && result.local_paths.contains_key(&f.path),
                &Location::Remote {
                    source,
                    account,
                    object,
                } => result.remote_keys.contains_key(&(source, account, object)),
            };
            if !Self::is_valid_entry(profile, &row)
                || result.rows.contains_key(&row.key.content)
                || duplicate
            {
                return Err(LibraryError::Invalid);
            }
            let id = row.key.content;
            result.index_update(id, &row, true);
            result.rows.insert(id, row);
        }
        Ok(result)
    }

    fn index_update(&mut self, id: ContentId, entry: &Entry, add: bool) {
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

    fn replace_row(&mut self, id: ContentId, next: Option<Entry>) -> Option<Entry> {
        let old = self.rows.remove(&id);
        if let Some(ref prev) = old {
            self.index_update(id, prev, false);
        }
        if let Some(entry) = next {
            self.index_update(id, &entry, true);
            self.rows.insert(id, entry);
        }
        if let Some(undo) = &mut self.undo {
            undo.push((id, old.clone()));
        }
        old
    }

    fn rollback(&mut self, undo: Vec<(ContentId, Option<Entry>)>, prev_max_opened: u64) {
        for (id, original) in undo.into_iter().rev() {
            self.replace_row(id, original);
        }
        self.max_last_opened = prev_max_opened;
    }

    /// Run `edit` in place and then `commit` with only the IDs whose row value
    /// changed. Rolls back every in-memory mutation if either closure fails.
    pub fn try_update<T, E>(
        &mut self,
        edit: impl FnOnce(&mut Self) -> Result<T, E>,
        commit: impl FnOnce(&Self, &[ContentId]) -> Result<(), E>,
    ) -> Result<T, E> {
        let prev_max_opened = self.max_last_opened;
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
            if seen.insert(*id) && self.rows.get(id) != original.as_ref() {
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
        self.rows.values()
    }
    pub fn get(&self, key: MediaKey) -> Option<&Entry> {
        self.rows.get(&key.content).filter(|entry| entry.key == key)
    }
    pub fn get_by_id(&self, id: ContentId) -> Option<&Entry> {
        self.rows.get(&id)
    }

    /// O(1) lookup for the currently available local entry at `path`.
    pub fn local_by_path(&self, path: &Path) -> Option<&Entry> {
        self.rows.get(self.local_paths.get(path)?)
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

    fn next_content_id(&self) -> Result<ContentId, LibraryError> {
        self.last_id()
            .checked_add(1)
            .map(ContentId)
            .ok_or(LibraryError::Exhausted)
    }

    fn insert_new_local(
        &mut self,
        file: LocalFile,
        name: String,
    ) -> Result<MediaKey, LibraryError> {
        let content = self.next_content_id()?;
        let key = MediaKey {
            profile: self.profile,
            content,
            revision: ContentRevision(1),
        };
        self.replace_row(content, Some(Entry::new(key, Location::Local(file), name)));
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
        if self.offline_local_count == 0 {
            if let Some(&id) = self.local_paths.get(&file.path) {
                let row = &self.rows[&id];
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
                self.replace_row(
                    id,
                    Some(Entry {
                        available: false,
                        ..row.clone()
                    }),
                );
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
                ..self.rows[&id].clone()
            };
            self.replace_row(id, Some(row));
        }
        for (content, name, file) in updates {
            let next_row = match self.rows.get(&content) {
                Some(existing) => {
                    let row = Self::refreshed_local(existing, file, name);
                    if row == *existing {
                        continue;
                    }
                    row
                }
                None => Entry::new(
                    MediaKey {
                        profile: self.profile,
                        content,
                        revision: ContentRevision(1),
                    },
                    Location::Local(file),
                    name,
                ),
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
        if self.local_paths.contains_key(&file.path) {
            return Err(LibraryError::Occupied);
        }
        Ok(())
    }

    pub fn relink(&mut self, key: MediaKey, file: LocalFile) -> Result<(), LibraryError> {
        self.check_relink(key, &file)?;
        let name = title(&file.path)?;
        let updated = Self::refreshed_local(
            self.rows.get(&key.content).expect("checked row"),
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
        if let Some(&content) = self.remote_keys.get(&(id.source, id.account, id.object)) {
            let existing = &self.rows[&content];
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
        let key = MediaKey {
            profile: self.profile,
            content,
            revision,
        };
        let location = Location::Remote {
            source: id.source,
            account: id.account,
            object: id.object,
        };
        self.replace_row(content, Some(Entry::new(key, location, title)));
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
                self.max_last_opened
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
        let query_lower = query.trim().to_lowercase();
        let query_is_ascii = query_lower.is_ascii();
        let ascii_anchor = query_is_ascii
            .then(|| {
                query_lower
                    .split(|c: char| c.is_ascii_alphabetic())
                    .filter(|s| !s.is_empty())
                    .max_by_key(|s| s.len())
            })
            .flatten();
        let mut rows: Vec<(&Entry, Option<String>)> = self
            .entries()
            .filter_map(|row| {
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
                let matches_filter = match filter {
                    Filter::All => true,
                    Filter::Available => row.available,
                    Filter::Missing => !row.available,
                    Filter::Favorites => row.favorite,
                    Filter::Bookmarks => row.bookmarked,
                    Filter::Recent => row.last_opened.is_some(),
                };
                if !in_scope
                    || !matches_filter
                    || ascii_anchor.is_some_and(|part| !row.title.contains(part))
                {
                    return None;
                }
                if query_lower.is_empty() {
                    return Some((
                        row,
                        (!row.title.is_ascii()).then(|| row.title.to_lowercase()),
                    ));
                }
                if row.title.is_ascii() {
                    (query_is_ascii
                        && contains_ascii_ignore_case(
                            &row.title,
                            &query_lower,
                            ascii_anchor.is_some(),
                        ))
                    .then_some((row, None))
                } else {
                    let folded = row.title.to_lowercase();
                    folded.contains(&query_lower).then_some((row, Some(folded)))
                }
            })
            .collect();
        let order = |value: Ordering| if descending { value.reverse() } else { value };
        rows.sort_unstable_by(|(l, a), (r, b)| {
            match sort {
                Sort::Name => Ordering::Equal,
                Sort::Captured => optional(l.captured(), r.captured(), order),
                Sort::Recent => optional(l.last_opened, r.last_opened, order),
            }
            .then_with(|| {
                order(natural_ci(
                    a.as_deref().unwrap_or(&l.title),
                    b.as_deref().unwrap_or(&r.title),
                ))
            })
            .then_with(|| l.key.cmp(&r.key))
        });
        rows.into_iter().map(|(row, _)| row).collect()
    }
}

fn contains_ascii_ignore_case(haystack: &str, needle_lower: &str, anchored: bool) -> bool {
    let (h, n) = (haystack.as_bytes(), needle_lower.as_bytes());
    if h.len() < n.len() {
        return false;
    }
    if !anchored {
        let tail = n[n.len() - 1];
        if !haystack.contains(tail as char) && !haystack.contains(tail.to_ascii_uppercase() as char)
        {
            return false;
        }
    }
    let (lo, hi) = (n[0], n[0].to_ascii_uppercase());
    (0..=h.len() - n.len())
        .any(|i| (h[i] == lo || h[i] == hi) && h[i..i + n.len()].eq_ignore_ascii_case(n))
}

fn optional<T: Ord>(a: Option<T>, b: Option<T>, order: impl Fn(Ordering) -> Ordering) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => order(a.cmp(&b)),
        (a, b) => b.is_some().cmp(&a.is_some()),
    }
}

/// Compare digit runs without parsing into a finite-width integer.
/// ASCII letters are compared case-insensitively; non-ASCII strings are
/// pre-folded by the caller so ordering matches `natural(&a.to_lowercase(), &b.to_lowercase())`.
fn natural_ci(left: &str, right: &str) -> Ordering {
    let (mut a, mut b) = (left.as_bytes(), right.as_bytes());
    while let (Some(&x), Some(&y)) = (a.first(), b.first()) {
        if x.is_ascii_digit() && y.is_ascii_digit() {
            fn digits(s: &[u8]) -> (&[u8], &[u8]) {
                let end = s.iter().take_while(|n| n.is_ascii_digit()).count();
                let zeros = s[..end].iter().take_while(|&&n| n == b'0').count();
                (&s[zeros..end], &s[end..])
            }
            let ((n, ra), (m, rb)) = (digits(a), digits(b));
            let ord = n.len().cmp(&m.len()).then_with(|| n.cmp(m));
            if !ord.is_eq() {
                return ord;
            }
            (a, b) = (ra, rb);
        } else {
            let ord = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
            if !ord.is_eq() {
                return ord;
            }
            (a, b) = (&a[1..], &b[1..]);
        }
    }
    a.len().cmp(&b.len())
}

#[cfg(test)]
#[path = "library/tests.rs"]
mod tests;
