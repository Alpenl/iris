//! A selection points at an immutable directory named only by the archive SHA-256.
//! Interrupted copies are never selected. Old packages and user work remain intact.

use super::{
    Input, InstallError, InstallReview, InstalledPackage, Package, ReleaseVerifier,
    SelectedRelease, VerifiedSource, verified_release,
};
use iris_api::{PACKAGE_LIMIT, is_valid_id, v2::MESSAGE_LIMIT};
use iris_base::{
    bounded_json,
    fs_util::{self, FileStamp},
    semver::parse_semver,
    text::hex_encode,
};
use iris_core::ProfileMode;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf, Prefix},
    sync::Arc,
};

#[derive(Clone, Copy, Eq, PartialEq)]
enum Status {
    Active,
    Suspended,
    Removed,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    id: String,
    source: VerifiedSource,
    current: String,
    previous: Option<String>,
    versions: BTreeMap<String, [u8; 32]>,
    pinned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    removed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    suspended: bool,
}

impl Selection {
    fn check_update(&self, package: &Package, rollback: bool) -> Result<(), InstallError> {
        if self.id != package.manifest.id || self.source != package.source {
            return Err(InstallError::SourceChanged);
        }
        let version = &package.manifest.version;
        if self.removed && !rollback && &self.current == version {
            return (self.versions.get(version) == Some(&package.sha256))
                .then_some(())
                .ok_or(InstallError::Conflict);
        }
        if self.pinned {
            return Err(InstallError::Pinned);
        }
        if &self.current == version
            || self
                .versions
                .get(version)
                .is_some_and(|sha| sha != &package.sha256)
        {
            return Err(InstallError::Conflict);
        }
        if rollback {
            if self.removed || self.previous.as_ref() != Some(version) {
                return Err(InstallError::NoRollback);
            }
        } else if parse_semver(version)
            .zip(parse_semver(&self.current))
            .is_none_or(|(new, old)| new <= old)
        {
            return Err(InstallError::Conflict);
        }
        Ok(())
    }

    fn select(
        existing: Option<Self>,
        package: &Package,
        rollback: bool,
    ) -> Result<Self, InstallError> {
        let mut state = match existing {
            Some(mut state) => {
                state.check_update(package, rollback)?;
                if state.current != package.manifest.version {
                    state.previous = Some(std::mem::replace(
                        &mut state.current,
                        package.manifest.version.clone(),
                    ));
                }
                // An installation changes the selected bytes, never a
                // separate decision to suspend the plugin in this profile.
                state.removed = false;
                state
            }
            None => Self {
                id: package.manifest.id.clone(),
                source: package.source.clone(),
                current: package.manifest.version.clone(),
                previous: None,
                pinned: false,
                removed: false,
                suspended: false,
                versions: BTreeMap::new(),
            },
        };
        state.versions.insert(state.current.clone(), package.sha256);
        Ok(state)
    }
}

#[derive(Clone)]
pub struct InstallStore {
    root: PathBuf,
    owner: Arc<()>,
}

impl InstallStore {
    pub(crate) fn owns_selection(&self, selection: &SelectedRelease) -> bool {
        Arc::ptr_eq(&self.owner, &selection.owner)
    }

    pub fn belongs_to(&self, root: &Path) -> bool {
        self.root.as_os_str() == root.as_os_str()
    }

    pub fn open(root: &Path, mode: ProfileMode) -> Result<Self, InstallError> {
        if mode != ProfileMode::Normal {
            return Err(InstallError::ReadOnly);
        }
        if root.file_name().is_none() {
            return Err(InstallError::UnsafePath);
        }
        check_directory(root)?;
        Ok(Self {
            root: root.to_owned(),
            owner: Arc::new(()),
        })
    }

    fn selection_path(&self, id: &str) -> Result<PathBuf, InstallError> {
        if !is_valid_id(id) {
            return Err(InstallError::UnsafePath);
        }
        check_directory(&self.root)?;
        Ok(self.root.join(format!("{}.json", id.to_ascii_lowercase())))
    }

    pub(crate) fn revocations_path(&self) -> Result<PathBuf, InstallError> {
        check_directory(&self.root)?;
        Ok(self.root.join(".revocations"))
    }

    fn read_selection(&self, id: &str) -> Result<Option<(Selection, FileStamp)>, InstallError> {
        let selected = self.read_record(&id.to_ascii_lowercase())?;
        if selected.as_ref().is_some_and(|(state, _)| state.id != id) {
            return Err(InstallError::CorruptRecord);
        }
        Ok(selected)
    }

    fn read_record(&self, id: &str) -> Result<Option<(Selection, FileStamp)>, InstallError> {
        let path = self.selection_path(id)?;
        let Some((bytes, stamp)) = fs_util::read_stamped_file_bounded(&path, MESSAGE_LIMIT)? else {
            return Ok(None);
        };
        let state: Selection = bounded_json::decode_exact(&bytes, MESSAGE_LIMIT)
            .map_err(|_| InstallError::CorruptRecord)?;
        if !is_valid_id(&state.id)
            || !state.id.eq_ignore_ascii_case(id)
            || !state.source.valid()
            || !state.versions.contains_key(&state.current)
            || state
                .previous
                .as_ref()
                .is_some_and(|v| v == &state.current || !state.versions.contains_key(v))
            || state
                .versions
                .keys()
                .any(|v| v.trim().is_empty() || iris_api::validate_single_line(v, 64).is_err())
        {
            return Err(InstallError::CorruptRecord);
        }
        check_stamp(&path, &stamp)?;
        Ok(Some((state, stamp)))
    }

    fn object(&self, sha256: &[u8; 32]) -> PathBuf {
        self.root
            .join(hex_encode(sha256))
            .join("package.irisplugin")
    }

    fn load(
        &self,
        state: &Selection,
        version: &str,
        trust: &impl ReleaseVerifier,
    ) -> Result<(Package, PathBuf, FileStamp), InstallError> {
        let sha256 = state
            .versions
            .get(version)
            .ok_or(InstallError::CorruptRecord)?;
        if verified_release(trust, &state.id, version, *sha256)?.source != state.source {
            return Err(InstallError::SourceChanged);
        }
        let path = self.object(sha256);
        let (package, stamp) = read_package(&path, trust, Some(*sha256))?;
        if package.manifest.id != state.id
            || package.manifest.version != version
            || &package.sha256 != sha256
            || package.source != state.source
        {
            return Err(InstallError::CorruptRecord);
        }
        Ok((package, path, stamp))
    }

    pub fn selected(&self, id: &str) -> Result<Option<SelectedRelease>, InstallError> {
        Ok(self
            .read_selection(id)?
            .filter(|(s, _)| !s.removed)
            .map(|(s, stamp)| self.snapshot(s, stamp)))
    }

    fn snapshot(&self, state: Selection, record_stamp: FileStamp) -> SelectedRelease {
        SelectedRelease {
            sha256: state.versions[&state.current],
            id: state.id,
            version: state.current,
            source: state.source,
            pinned: state.pinned,
            suspended: state.suspended,
            owner: self.owner.clone(),
            record_stamp,
        }
    }

    pub fn selections(&self) -> Result<Vec<SelectedRelease>, InstallError> {
        self.scan_selections(Err)
    }

    pub fn repair_selections(&self) -> Result<(Vec<SelectedRelease>, usize), InstallError> {
        let mut unreadable = 0;
        let verified = self.scan_selections(|_| {
            unreadable += 1;
            Ok(())
        })?;
        Ok((verified, unreadable))
    }

    fn scan_selections(
        &self,
        mut invalid: impl FnMut(InstallError) -> Result<(), InstallError>,
    ) -> Result<Vec<SelectedRelease>, InstallError> {
        const MAX_RECORDS: usize = 1024;
        check_directory(&self.root)?;
        let (mut selected, mut records) = (BTreeMap::new(), 0);
        for entry in fs::read_dir(&self.root)? {
            let name = entry?.file_name();
            let Some(key) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
                continue;
            };
            records += 1;
            if records > MAX_RECORDS {
                return Err(InstallError::Limit);
            }
            if !is_valid_id(key) || key.bytes().any(|b| b.is_ascii_uppercase()) {
                invalid(InstallError::CorruptRecord)?;
                continue;
            }
            let (state, stamp) = match self.read_record(key) {
                Ok(Some(data)) => data,
                result => {
                    invalid(result.err().unwrap_or(InstallError::Stale))?;
                    continue;
                }
            };
            if !state.removed
                && selected
                    .insert(key.to_owned(), self.snapshot(state, stamp))
                    .is_some()
            {
                return Err(InstallError::Stale);
            }
        }
        Ok(selected.into_values().collect())
    }

    pub fn current(
        &self,
        id: &str,
        trust: &impl ReleaseVerifier,
    ) -> Result<Option<InstalledPackage>, InstallError> {
        let Some((state, stamp)) = self.read_selection(id)? else {
            return Ok(None);
        };
        if state.removed || state.suspended {
            return Ok(None);
        }
        let (package, _, _) = self.load(&state, &state.current, trust)?;
        FileStamp::verify(&self.selection_path(id)?, Some(&stamp))?;
        Ok(Some(InstalledPackage {
            package,
            selected: self.snapshot(state, stamp),
        }))
    }

    pub(crate) fn verify_selection_live(
        &self,
        selected: &SelectedRelease,
    ) -> Result<(), InstallError> {
        if selected.suspended || !Arc::ptr_eq(&self.owner, &selected.owner) {
            return Err(InstallError::Stale);
        }
        FileStamp::verify(
            &self.selection_path(selected.id())?,
            Some(&selected.record_stamp),
        )
        .map_err(|_| InstallError::Stale)
    }

    pub(crate) fn verify_cached(
        &self,
        package: &InstalledPackage,
        selected: &SelectedRelease,
        trust: &impl ReleaseVerifier,
    ) -> Result<(), InstallError> {
        if !package.matches_selection(selected) {
            return Err(InstallError::Stale);
        }
        let Some((state, stamp)) = self.read_selection(selected.id())? else {
            return Err(InstallError::Stale);
        };
        if state.removed || state.suspended || !self.snapshot(state, stamp).same_selection(selected)
        {
            return Err(InstallError::Stale);
        }
        package.verify(trust)?;
        let (bytes, _) = read_local(&self.object(&selected.sha256), PACKAGE_LIMIT)?;
        if digest(&SHA256, &bytes).as_ref() != selected.sha256.as_slice() {
            return Err(InstallError::Untrusted);
        }
        FileStamp::verify(&self.selection_path(selected.id())?, Some(&stamp))?;
        Ok(())
    }

    pub fn review(
        &self,
        path: &Path,
        trust: &impl ReleaseVerifier,
    ) -> Result<InstallReview, InstallError> {
        self.review_file(path, trust, None)
    }

    pub(crate) fn review_file(
        &self,
        path: &Path,
        trust: &impl ReleaseVerifier,
        expected: Option<[u8; 32]>,
    ) -> Result<InstallReview, InstallError> {
        let (package, input_stamp) = read_package(path, trust, expected)?;
        self.review_package(package, Input::File(path.to_owned(), input_stamp))
    }

    pub(crate) fn review_embedded(
        &self,
        bytes: &'static [u8],
        trust: &impl ReleaseVerifier,
        expected: [u8; 32],
    ) -> Result<InstallReview, InstallError> {
        let package = Package::check(bytes.to_owned(), trust, Some(expected))?;
        self.review_package(package, Input::Embedded)
    }

    fn review_package(
        &self,
        package: Package,
        input: Input,
    ) -> Result<InstallReview, InstallError> {
        let state = self.read_selection(&package.manifest.id)?;
        if let Some((prior, _)) = &state {
            prior.check_update(&package, false)?;
        }
        Ok(InstallReview {
            package,
            input,
            owner: self.owner.clone(),
            record_stamp: state.as_ref().map(|(_, stamp)| *stamp),
            prior_version: state.and_then(|(s, _)| (!s.removed).then_some(s.current)),
            rollback: false,
        })
    }

    pub fn review_rollback(
        &self,
        id: &str,
        trust: &impl ReleaseVerifier,
    ) -> Result<InstallReview, InstallError> {
        let (state, stamp) = self.read_selection(id)?.ok_or(InstallError::NoRollback)?;
        if state.removed {
            return Err(InstallError::NoRollback);
        }
        if state.pinned {
            return Err(InstallError::Pinned);
        }
        let version = state.previous.as_deref().ok_or(InstallError::NoRollback)?;
        trust.check_rollback(id, version)?;
        let (package, input, input_stamp) = self.load(&state, version, trust)?;
        Ok(InstallReview {
            package,
            input: Input::File(input, input_stamp),
            owner: self.owner.clone(),
            record_stamp: Some(stamp),
            prior_version: Some(state.current),
            rollback: true,
        })
    }

    pub fn install(
        &self,
        review: InstallReview,
        trust: &impl ReleaseVerifier,
    ) -> Result<InstalledPackage, InstallError> {
        if !Arc::ptr_eq(&self.owner, &review.owner) {
            return Err(InstallError::Stale);
        }
        let package = &review.package;
        review.recheck(trust)?;
        review.input.check()?;
        let id = &package.manifest.id;
        let path = self.selection_path(id)?;
        let _writer = fs_util::lock_file(&path.with_extension("lock"))?;
        let existing = self.read_selection(id)?;
        if existing.as_ref().map(|(_, stamp)| *stamp) != review.record_stamp {
            return Err(InstallError::Stale);
        }
        let next = Selection::select(existing.map(|(s, _)| s), package, review.rollback)?;
        let object = self.object(&package.sha256);
        let stamp = self.retain_archive(&object, &package.bytes)?;
        let record_stamp = publish(&path, &next, review.record_stamp.as_ref(), || {
            review.recheck(trust)?;
            review.input.check()?;
            check_stamp(&object, &stamp)
        })?;
        Ok(InstalledPackage {
            package: review.package,
            selected: self.snapshot(next, record_stamp),
        })
    }

    pub fn uninstall(&self, selected: &SelectedRelease) -> Result<(), InstallError> {
        self.change_status(selected, Status::Removed)
    }

    pub fn set_suspended(
        &self,
        selected: &SelectedRelease,
        suspended: bool,
    ) -> Result<(), InstallError> {
        self.change_status(
            selected,
            if suspended {
                Status::Suspended
            } else {
                Status::Active
            },
        )
    }

    fn mutate_selection(
        &self,
        id: &str,
        owner: &Arc<()>,
        update: impl FnOnce(&mut Selection, FileStamp) -> Result<bool, InstallError>,
    ) -> Result<(), InstallError> {
        if !Arc::ptr_eq(&self.owner, owner) {
            return Err(InstallError::Stale);
        }
        let path = self.selection_path(id)?;
        let _writer = fs_util::lock_file(&path.with_extension("lock"))?;
        let (mut state, stamp) = self.read_selection(id)?.ok_or(InstallError::Stale)?;
        if state.removed {
            return Err(InstallError::Stale);
        }
        if update(&mut state, stamp)? {
            publish(&path, &state, Some(&stamp), || Ok(()))?;
        }
        Ok(())
    }

    fn change_status(
        &self,
        selected: &SelectedRelease,
        status: Status,
    ) -> Result<(), InstallError> {
        self.mutate_selection(selected.id(), &selected.owner, |state, stamp| {
            if (status != Status::Removed && state.suspended == (status == Status::Suspended))
                || selected.suspended != state.suspended
                || !selected.matches_parts(
                    &self.owner,
                    stamp,
                    (
                        &state.id,
                        &state.current,
                        &state.source,
                        state.versions[&state.current],
                    ),
                    state.pinned,
                )
            {
                return Err(InstallError::Stale);
            }
            match status {
                Status::Removed => state.removed = true,
                Status::Suspended => state.suspended = true,
                Status::Active => state.suspended = false,
            }
            Ok(true)
        })
    }

    fn set_record_pinned(
        &self,
        id: &str,
        owner: &Arc<()>,
        expected: FileStamp,
        pinned: bool,
    ) -> Result<(), InstallError> {
        self.mutate_selection(id, owner, |state, stamp| {
            if stamp != expected {
                return Err(InstallError::Stale);
            }
            let changed = state.pinned != pinned;
            state.pinned = pinned;
            Ok(changed)
        })
    }

    pub fn set_pinned(&self, package: &InstalledPackage, pinned: bool) -> Result<(), InstallError> {
        self.set_selection_pinned(&package.selected, pinned)
    }

    pub fn set_selection_pinned(
        &self,
        selection: &SelectedRelease,
        pinned: bool,
    ) -> Result<(), InstallError> {
        self.set_record_pinned(
            &selection.id,
            &selection.owner,
            selection.record_stamp,
            pinned,
        )
    }

    fn retain_archive(&self, object: &Path, bytes: &[u8]) -> Result<FileStamp, InstallError> {
        let directory = object.parent().ok_or(InstallError::UnsafePath)?;
        check_directory(&self.root)?;
        match fs::create_dir(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        check_directory(directory)?;
        let missing = match fs::symlink_metadata(object) {
            Ok(_) => false,
            Err(error) if error.kind() == io::ErrorKind::NotFound => true,
            Err(error) => return Err(error.into()),
        };
        if missing {
            match fs_util::atomic_write_private_checked(object, bytes, || {
                check_directory(directory).map_err(io::Error::other)?;
                FileStamp::verify(object, None)
            }) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        check_directory(directory)?;
        let (file, stamp) = fs_util::open_stamped_file(object)?.ok_or(InstallError::Conflict)?;
        if stamp.len() != bytes.len() as u64 || !fs_util::file_matches_bytes(file, bytes)? {
            return Err(InstallError::Conflict);
        }
        Ok(stamp)
    }
}

impl Input {
    fn check(&self) -> Result<(), InstallError> {
        match self {
            Self::File(path, stamp) => check_stamp(path, stamp),
            // The reviewed bytes come from this executable, never a replaceable path.
            Self::Embedded => Ok(()),
        }
    }
}

fn publish(
    path: &Path,
    state: &Selection,
    original: Option<&FileStamp>,
    confirm: impl Fn() -> Result<(), InstallError>,
) -> Result<FileStamp, InstallError> {
    let bytes = bounded_json::encode(state, MESSAGE_LIMIT).map_err(|_| InstallError::Limit)?;
    let parent = path.parent().ok_or(InstallError::UnsafePath)?;
    check_directory(parent)?;
    let mut rejection = None;
    let handle = fs_util::atomic_write_private_checked(path, bytes, || {
        confirm()
            .and_then(|()| check_directory(parent))
            .map_err(|error| {
                rejection = Some(error);
                io::Error::other("installation changed before publication")
            })?;
        FileStamp::verify(path, original)
    })
    .map_err(|error| rejection.unwrap_or_else(|| error.into()))?;
    Ok(FileStamp::published(path, handle)?)
}

fn check_directory(directory: &Path) -> Result<(), InstallError> {
    if !directory.is_absolute() {
        return Err(InstallError::UnsafePath);
    }
    let mut prefix = PathBuf::new();
    for part in directory.components() {
        match part {
            Component::ParentDir | Component::CurDir => return Err(InstallError::UnsafePath),
            Component::Prefix(v)
                if !matches!(v.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) =>
            {
                return Err(InstallError::UnsafePath);
            }
            Component::Prefix(_) | Component::RootDir => prefix.push(part),
            Component::Normal(_) => {
                prefix.push(part);
                let meta = fs::symlink_metadata(&prefix)?;
                if !meta.is_dir() || fs_util::is_symlink_or_reparse(&meta) {
                    return Err(InstallError::UnsafePath);
                }
            }
        }
    }
    Ok(())
}

fn check_stamp(path: &Path, stamp: &FileStamp) -> Result<(), InstallError> {
    check_directory(path.parent().ok_or(InstallError::UnsafePath)?)?;
    FileStamp::verify(path, Some(stamp)).map_err(|_| InstallError::Stale)
}

pub(crate) fn read_local(path: &Path, limit: usize) -> Result<(Vec<u8>, FileStamp), InstallError> {
    check_directory(path.parent().ok_or(InstallError::UnsafePath)?)?;
    let (bytes, stamp) = fs_util::read_stamped_file_bounded(path, limit)?
        .ok_or(InstallError::Io(io::ErrorKind::NotFound))?;
    check_stamp(path, &stamp)?;
    Ok((bytes, stamp))
}

fn read_package(
    path: &Path,
    trust: &impl ReleaseVerifier,
    expected: Option<[u8; 32]>,
) -> Result<(Package, FileStamp), InstallError> {
    let (bytes, stamp) = read_local(path, PACKAGE_LIMIT)?;
    let package = Package::check(bytes, trust, expected)?;
    check_stamp(path, &stamp)?;
    Ok((package, stamp))
}
