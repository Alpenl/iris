//! Offline rescue of user work. Read only the selected generation. A trial
//! may be incomplete and a retained generation may predate the user's edits.
use super::{
    Failure, LocalLauncher, Mode, Result, Snapshot, StagingGuard, check_space, checked_root, nonce,
    publish,
};
use crate::recovery::{
    journal::{Journal, ReadLease},
    status::{self, Selection},
};
use iris_base::{
    fs_util::{self, FileStamp, new_file::checkpoint_digest},
    text::hex_encode,
};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

const OUTPUT: &str = "Iris-recovered-work";

/// The caller must show the summary and obtain fresh local confirmation.
/// No program, device credential or plugin is opened to recover these files.
pub struct WorkExport {
    local: LocalLauncher,
    lease: ReadLease,
    selection: Selection,
    withdrawn: bool,
    source: PathBuf,
    format: FileStamp,
    snapshot: Snapshot,
    destination: PathBuf,
    directory: File,
    code: String,
}

impl WorkExport {
    /// Use a separately supplied expected installation scope, never a target
    /// or path supplied by a package. Preview acquires no write authority.
    pub fn review(
        control: &Path,
        channel: &str,
        install_type: &str,
        repository: &str,
        mode: Mode,
        destination: &Path,
    ) -> Result<Self> {
        let target = status::host_target(channel, install_type, repository, mode)?;
        checked_root(control)?;
        checked_root(destination)?;
        let storage = control.ancestors().nth(3).ok_or(Failure::InvalidRecord)?;
        checked_root(storage)?;
        let mut local = LocalLauncher::open_work(storage, &target)?;
        if control != local.control
            || destination.starts_with(storage)
            || storage.starts_with(destination)
        {
            return Err(Failure::InvalidRecord);
        }
        let directory = fs_util::hold_directory(destination)?;
        let storage_handle = fs_util::open_directory(storage)?;
        for ancestor in destination.ancestors().filter(|p| p.is_absolute()) {
            if fs_util::same_directory(&storage_handle, &fs_util::open_directory(ancestor)?)? {
                return Err(Failure::InvalidRecord);
            }
        }
        if fs::read_dir(destination)?.next().transpose()?.is_some() {
            return Err(Failure::Replay);
        }
        let lease = Journal::inspect(control, target)?;
        let state = lease.state()?;
        let data = state.active.data;
        let withdrawn = local.withdrawals.contains(state.active.program.tree)?;
        let generation = local.profile_generation(data.profile, data.generation);
        local.validate_profile(data)?;
        let format = FileStamp::read(&generation.join("format.txt"))?.ok_or(Failure::BadProfile)?;
        let source = generation.join("work");
        let snapshot = Snapshot::capture(&source)?;
        check_space(destination, snapshot.bytes)?;
        let code = hex_encode(&checkpoint_digest(&[
            nonce()?.as_bytes(),
            control.as_os_str().as_encoded_bytes(),
            destination.as_os_str().as_encoded_bytes(),
            &state.active.program.tree,
            &data.profile.to_le_bytes(),
            &data.generation.to_le_bytes(),
            &snapshot.bytes.to_le_bytes(),
        ]));
        let mut review = Self {
            local,
            lease,
            selection: status::selection(state),
            withdrawn,
            source,
            format,
            snapshot,
            destination: destination.to_owned(),
            directory,
            code,
        };
        review.verify(None)?;
        Ok(review)
    }

    pub fn selection(&self) -> Selection {
        self.selection
    }
    pub fn withdrawn(&self) -> bool {
        self.withdrawn
    }
    pub fn files(&self) -> usize {
        self.snapshot.files
    }
    pub fn bytes(&self) -> u64 {
        self.snapshot.bytes
    }
    pub fn code(&self) -> &str {
        &self.code
    }

    fn verify(&mut self, scratch: Option<&StagingGuard>) -> Result<()> {
        let active = self.lease.state()?.active;
        if self.local.withdrawals.contains(active.program.tree)? != self.withdrawn {
            return Err(Failure::Replay);
        }
        let data = active.data;
        self.local.validate_profile(data)?;
        let format = self
            .local
            .profile_generation(data.profile, data.generation)
            .join("format.txt");
        FileStamp::verify(&format, Some(&self.format))?;
        self.snapshot.verify(&self.source)?;
        checked_root(&self.destination)?;
        if !fs_util::same_directory(
            &self.directory,
            &fs_util::open_directory(&self.destination)?,
        )? {
            return Err(Failure::Replay);
        }
        let mut found = fs::read_dir(&self.destination)?;
        match (found.next().transpose()?, scratch) {
            (None, None) => {}
            (Some(entry), Some(stage))
                if entry.path() == stage.path()
                    && fs_util::same_directory(
                        &stage.identity,
                        &fs_util::open_directory(stage.path())?,
                    )?
                    && found.next().transpose()?.is_none() => {}
            _ => return Err(Failure::Replay),
        }
        Ok(())
    }

    /// Publish one new user-readable directory. Never promote a pending
    /// trial, restore a grant, replace a backup or update the selector.
    pub fn export(mut self) -> Result<()> {
        self.verify(None)?;
        let guard = StagingGuard::create(&self.destination, ".iris-export")?;
        let copy = guard.path().join(OUTPUT);
        self.snapshot.copy(&self.source, &copy)?;
        self.snapshot.verify_copy(&self.source, &copy)?;
        self.verify(Some(&guard))?;
        publish(&copy, &self.destination.join(OUTPUT))
    }
}
