//! Explicit single-file saves. The desktop owns the chooser and schedules bounded
//! steps on a managed worker. No private queue, stored URL, or background retry.
use crate::resources::{MAX_READ_BYTES, ReadError, ReadHandle, ReadPurpose};
use iris_base::{
    fs_util::new_file::{FileCheckpoint, NewFile, PendingFile},
    rt::{CancelCallbackRegistration, CancelToken},
};
use iris_core::ProfileMode;
use std::{fmt, io, sync::Arc};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum DownloadError {
    Read(ReadError),
    WaitingForNetwork,
    WaitingForSpace,
    Output(io::ErrorKind),
    NotResumable,
    CheckpointUnavailable,
    Closed,
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => error.fmt(f),
            Self::WaitingForNetwork => f.write_str("download waiting for network"),
            Self::WaitingForSpace => f.write_str("insufficient disk space"),
            Self::Output(kind) => write!(f, "cannot verify or save download ({kind})"),
            Self::NotResumable => f.write_str("download requires a fresh start"),
            Self::CheckpointUnavailable => f.write_str("download checkpoint unavailable"),
            Self::Closed => f.write_str("download already closed"),
        }
    }
}

impl std::error::Error for DownloadError {}

impl From<ReadError> for DownloadError {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Transport => Self::WaitingForNetwork,
            other => Self::Read(other),
        }
    }
}

impl From<io::Error> for DownloadError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Self::WaitingForSpace,
            kind => Self::Output(kind),
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum DownloadStep {
    More { confirmed: u64, total: u64 },
    Saved { bytes: u64, sha256: [u8; 32] },
}

type Step = Result<DownloadStep, DownloadError>;

pub struct Download {
    active: Option<Transfer>,
    cancel: CancelToken,
}

struct Transfer {
    reader: ReadHandle,
    file: PendingFile,
    resumed: bool,
}

/// An in-session checkpoint. Dropping it discards the unpublished file.
/// The old reader is revoked and retained solely to compare the authority.
pub struct PausedDownload(Transfer);

fn require_download(mode: ProfileMode, reader: &ReadHandle) -> Result<(), ReadError> {
    if mode != ProfileMode::Normal {
        return Err(ReadError::Denied);
    }
    reader.check()?;
    if reader.purpose() != ReadPurpose::Download {
        return Err(ReadError::Denied);
    }
    if reader.range() != (0..reader.size()) {
        return Err(ReadError::InvalidRange);
    }
    Ok(())
}

impl Download {
    /// The caller supplies independent, trusted read and save decisions for this gesture.
    pub fn start(
        mode: ProfileMode,
        reader: ReadHandle,
        target: NewFile,
        expected_sha256: Option<[u8; 32]>,
    ) -> Result<Self, DownloadError> {
        require_download(mode, &reader)?;
        let file = target.stage(reader.size(), expected_sha256)?;
        reader.check()?;
        Ok(Self::active(Transfer {
            reader,
            file,
            resumed: false,
        }))
    }

    /// Presentation only. No read permission is minted to decide whether
    /// the explicit resume action is relevant to this selection.
    pub fn matches_checkpoint(
        source: &crate::resources::ReadSource,
        target: &NewFile,
        receipt: &FileCheckpoint,
    ) -> bool {
        source
            .resume_candidate()
            .is_some_and(|(binding, size)| receipt.matches(target, binding, size))
    }

    /// Bind this output's cancellation before rehashing its stored bytes.
    /// Only this reader is interrupted. A sibling's grant is independent.
    pub fn reopen_cancellable(
        mode: ProfileMode,
        reader: ReadHandle,
        target: NewFile,
        receipt: &FileCheckpoint,
        owner: &CancelToken,
    ) -> Result<ReopenedDownload, DownloadError> {
        owner
            .link(&reader.cancellation())
            .map_err(|_| ReadError::Revoked)?;
        Self::reopen(mode, reader, target, receipt)
    }

    /// The picker and the anonymous HTTP resource have both been selected
    /// again. A matching receipt is evidence of bytes, never authorization.
    /// Do not publish or append until the owning profile has claimed it.
    pub fn reopen(
        mode: ProfileMode,
        reader: ReadHandle,
        target: NewFile,
        receipt: &FileCheckpoint,
    ) -> Result<ReopenedDownload, DownloadError> {
        require_download(mode, &reader)?;
        let binding = reader.resume_binding().ok_or(DownloadError::NotResumable)?;
        if !receipt.matches(&target, binding, reader.size()) {
            return Err(ReadError::Changed.into());
        }
        let file = target.reopen(receipt, binding, reader.size(), || {
            reader.check().is_ok() && reader.cacheable()
        });
        let file = match file {
            Ok(file) => file,
            Err(error) => {
                reader.check()?;
                if !reader.cacheable() {
                    return Err(DownloadError::NotResumable);
                }
                return Err(error.into());
            }
        };
        let pending = ReopenedDownload(Some(Transfer {
            reader,
            file,
            resumed: true,
        }));
        pending.check()?;
        Ok(pending)
    }

    fn active(transfer: Transfer) -> Self {
        Self {
            cancel: transfer.reader.cancellation(),
            active: Some(transfer),
        }
    }

    /// Interrupt this reader even while the transport is blocked.
    pub fn cancellation(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// This can turn false after any response, including the first range.
    pub fn can_pause(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|t| t.reader.cacheable() && t.reader.check().is_ok())
    }

    pub fn cancel(&mut self) {
        self.cancel.cancel();
        self.active = None;
    }

    pub fn pause(self) -> Result<PausedDownload, DownloadError> {
        let transfer = self.active.ok_or(DownloadError::Closed)?;
        match transfer.reader.check() {
            Ok(()) | Err(ReadError::Expired) => {}
            Err(error) => return Err(error.into()),
        }
        if !transfer.reader.cacheable() {
            return Err(DownloadError::NotResumable);
        }
        transfer.file.check()?;
        transfer.reader.revoke();
        Ok(PausedDownload(transfer))
    }

    /// Run at most one exact network read. A no-store response may complete an
    /// explicit save, but never becomes a reusable checkpoint on interruption.
    pub fn advance(&mut self) -> Step {
        self.advance_with(None)
    }

    /// A single transfer serves two independently approved saves only when
    /// their next range and authority match. Neither reader owns the other.
    pub fn advance_together(&mut self, other: &mut Self) -> (Step, Step) {
        let Some(shared) = SharedRead::new(self, other) else {
            return (self.advance(), other.advance());
        };
        let range = shared.reader.range();
        let result = shared
            .reader
            .read_at(range.start, (range.end - range.start) as usize);
        // Another task may have disabled reuse before this GET could
        // start. A rejected HTTP request revokes the whole source instead.
        let not_started = matches!(result, Err(ReadError::Denied))
            && matches!(shared.reader.check(), Err(ReadError::Denied));
        drop(shared);
        if not_started {
            return (self.advance(), other.advance());
        }
        if let Err(error @ (ReadError::Changed | ReadError::InvalidResponse | ReadError::Denied)) =
            result
        {
            // read_at already withdrew the source. Checking its recipients
            // again here would hide the failed validator behind Revoked.
            self.cancel();
            other.cancel();
            let failed = Err(DownloadError::Read(error));
            return (failed, failed);
        }
        let mut reply = RangeReply::new(result.as_deref().map_err(|error| *error));
        (
            self.advance_with(Some(&mut reply)),
            other.advance_with(Some(&mut reply)),
        )
    }

    fn advance_with(&mut self, shared: Option<&mut RangeReply<'_>>) -> Step {
        let transfer = self.active.as_mut().ok_or(DownloadError::Closed)?;
        let result = transfer.receive(shared);
        let keep = match result {
            Ok(DownloadStep::More { .. }) => true,
            Err(
                DownloadError::WaitingForNetwork
                | DownloadError::WaitingForSpace
                | DownloadError::Read(ReadError::Expired),
            ) => transfer.reader.cacheable(),
            _ => false,
        };
        if !keep {
            self.cancel();
        }
        result
    }
}

/// One response, consumed only after each recipient rechecks its grant,
/// output and offset. A cancelled or ineligible reader consumes nothing.
struct RangeReply<'a> {
    result: Result<&'a [u8], ReadError>,
    used: bool,
}

impl<'a> RangeReply<'a> {
    fn new(result: Result<&'a [u8], ReadError>) -> Self {
        Self {
            result,
            used: false,
        }
    }

    fn take(&mut self, reusable: bool) -> Result<Option<&'a [u8]>, ReadError> {
        let bytes = self.result?;
        if self.used && !reusable {
            return Ok(None);
        }
        self.used = true;
        Ok(Some(bytes))
    }
}

impl Transfer {
    fn next_range(&self) -> Result<(u64, usize), DownloadError> {
        self.reader.check()?;
        if self.resumed && !self.reader.cacheable() {
            return Err(DownloadError::NotResumable);
        }
        self.file.check()?;
        let offset = self.file.confirmed();
        let remaining = self
            .reader
            .size()
            .checked_sub(offset)
            .ok_or(ReadError::InvalidRange)?;
        Ok((offset, remaining.min(MAX_READ_BYTES as u64) as usize))
    }

    fn receive(&mut self, shared: Option<&mut RangeReply<'_>>) -> Step {
        let (offset, length) = self.next_range()?;
        let reader = &self.reader;
        let file = &mut self.file;
        if length != 0 {
            let own;
            let received = match shared {
                Some(reply) => reply.take(reader.cacheable())?,
                None => None,
            };
            let bytes = match received {
                Some(block) => block,
                None => {
                    own = reader.read_at(offset, length)?;
                    &own
                }
            };
            if bytes.len() != length {
                return Err(ReadError::InvalidResponse.into());
            }
            reader.check()?;
            if self.resumed && !reader.cacheable() {
                return Err(DownloadError::NotResumable);
            }
            file.append(bytes)?;
            reader.check()?;
        }
        if file.confirmed() < reader.size() {
            return Ok(DownloadStep::More {
                confirmed: file.confirmed(),
                total: reader.size(),
            });
        }
        let valid = || reader.check().is_ok() && (!self.resumed || reader.cacheable());
        let sha256 = match file.publish(valid) {
            Ok(hash) => hash,
            Err(error) => {
                reader.check()?;
                if self.resumed && !reader.cacheable() {
                    return Err(DownloadError::NotResumable);
                }
                return Err(error.into());
            }
        };
        Ok(DownloadStep::Saved {
            bytes: reader.size(),
            sha256,
        })
    }
}

/// A verified local prefix still owned by the previous receipt. Dropping a
/// probe before SQLite accepts the claim leaves the original stage in place.
pub struct ReopenedDownload(Option<Transfer>);

impl Drop for ReopenedDownload {
    fn drop(&mut self) {
        if let Some(transfer) = self.0.take() {
            transfer.file.leave_checkpoint();
        }
    }
}

impl ReopenedDownload {
    pub fn check(&self) -> Result<(), DownloadError> {
        let transfer = self.0.as_ref().ok_or(DownloadError::Closed)?;
        // Recheck the selected leaf, directory, stage and live grant on
        // both sides of the profile writer's asynchronous claim.
        transfer.next_range()?;
        Ok(())
    }

    /// The owning profile has atomically retired the old receipt. Ordinary
    /// cancellation and any subsequent failure must now discard this prefix.
    pub fn claim(mut self) -> Result<Download, DownloadError> {
        let transfer = self.0.take().ok_or(DownloadError::Closed)?;
        transfer.next_range()?;
        Ok(Download::active(transfer))
    }
}

impl PausedDownload {
    pub fn confirmed(&self) -> u64 {
        self.0.file.confirmed()
    }

    pub fn can_retain(&self) -> bool {
        (1..self.0.reader.size()).contains(&self.confirmed())
            && self.0.reader.resume_binding().is_some()
    }

    /// Rehash before the host writes an explicitly requested local record.
    /// The paused reader has already relinquished its own request token.
    pub fn checkpoint(&mut self) -> Result<FileCheckpoint, DownloadError> {
        let reader = &self.0.reader;
        let binding = reader.resume_binding().ok_or(DownloadError::NotResumable)?;
        let receipt = self.0.file.checkpoint(binding, || reader.may_retain());
        if !self.can_retain() {
            return Err(DownloadError::NotResumable);
        }
        Ok(receipt?)
    }

    /// Call only when the corresponding durable receipt has committed.
    pub fn leave_checkpoint(self) {
        self.0.file.leave_checkpoint();
    }

    /// The independent save can be cancelled during the local prefix
    /// rehash, before this function returns a live Download to the worker.
    pub fn resume_cancellable(
        self,
        mode: ProfileMode,
        reader: ReadHandle,
        owner: &CancelToken,
    ) -> Result<Download, DownloadError> {
        owner
            .link(&reader.cancellation())
            .map_err(|_| ReadError::Revoked)?;
        self.resume(mode, reader)
    }

    /// A fresh grant from the very same login, object, revision and byte
    /// representation is mandatory, even for an equal-size replacement.
    pub fn resume(
        mut self,
        mode: ProfileMode,
        reader: ReadHandle,
    ) -> Result<Download, DownloadError> {
        require_download(mode, &reader)?;
        let old = &self.0.reader;
        if old.identity() != reader.identity()
            || old.size() != reader.size()
            || !old.same_authority(&reader)
        {
            return Err(ReadError::Changed.into());
        }
        if !reader.cacheable() {
            return Err(DownloadError::NotResumable);
        }
        let verified = self
            .0
            .file
            .verify_prefix(|| reader.check().is_ok() && reader.cacheable());
        reader.check()?;
        if !reader.cacheable() {
            return Err(DownloadError::NotResumable);
        }
        verified?;
        self.0.resumed = self.confirmed() != 0;
        self.0.reader = reader;
        Ok(Download::active(self.0))
    }
}

struct SharedRead {
    reader: Arc<ReadHandle>,
    _registrations: [CancelCallbackRegistration; 2],
}

impl SharedRead {
    fn new(first: &Download, second: &Download) -> Option<Self> {
        let left = first.active.as_ref()?;
        let right = second.active.as_ref()?;
        let (offset, length) = left.next_range().ok()?;
        if length == 0 || right.next_range().ok()? != (offset, length) {
            return None;
        }
        let reader = left
            .reader
            .shared_read(&right.reader, offset..offset.checked_add(length as u64)?)
            .ok()?;
        let reader = Arc::new(reader);
        let group = Arc::downgrade(&reader);
        let release: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            // Resource membership includes expiry as well as explicit revocation.
            if let Some(group) = group.upgrade()
                && group.check_readers().is_err()
            {
                group.revoke();
            }
        });
        let registrations = [
            first
                .cancellation()
                .register_callback(Arc::clone(&release))
                .ok()?,
            second.cancellation().register_callback(release).ok()?,
        ];
        Some(Self {
            reader,
            _registrations: registrations,
        })
    }
}

#[cfg(test)]
mod tests {
    mod recovery;

    use super::*;
    use crate::resources::{ReadSource, ResourceId};
    use std::{
        ops::Range,
        path::Path,
        time::{Duration, Instant},
    };
    use tempfile::tempdir;

    const ID: ResourceId = ResourceId {
        profile: 1,
        account: 2,
        source: 3,
        object: 4,
        revision: 5,
        representation: 6,
    };
    const SIZE: u64 = MAX_READ_BYTES as u64 + 3;

    fn source(id: ResourceId) -> ReadSource {
        let mut bytes = vec![71; MAX_READ_BYTES];
        bytes.extend_from_slice(b"end");
        ReadSource::from_bytes(id, bytes.into())
    }

    fn grant(source: &ReadSource, purpose: ReadPurpose, range: Range<u64>) -> ReadHandle {
        source
            .grant(purpose, range, Instant::now() + Duration::from_secs(60))
            .unwrap()
    }

    fn start(source: &ReadSource, path: &Path) -> Download {
        Download::start(
            ProfileMode::Normal,
            grant(source, ReadPurpose::Download, 0..SIZE),
            NewFile::selected(path).unwrap(),
            None,
        )
        .unwrap()
    }

    fn more() -> Step {
        Ok(DownloadStep::More {
            confirmed: MAX_READ_BYTES as u64,
            total: SIZE,
        })
    }

    #[test]
    fn a_full_grant_and_explicit_normal_session_are_required_before_staging() {
        let root = tempdir().unwrap();
        let path = root.path().join("save");
        let source = source(ID);
        for (mode, purpose, range, denial) in [
            (
                ProfileMode::Normal,
                ReadPurpose::Preview,
                0..SIZE,
                ReadError::Denied,
            ),
            (
                ProfileMode::Normal,
                ReadPurpose::Download,
                1..SIZE,
                ReadError::InvalidRange,
            ),
            (
                ProfileMode::Normal,
                ReadPurpose::Download,
                0..SIZE - 1,
                ReadError::InvalidRange,
            ),
            (
                ProfileMode::Private,
                ReadPurpose::Download,
                0..SIZE,
                ReadError::Denied,
            ),
            (
                ProfileMode::Safe,
                ReadPurpose::Download,
                0..SIZE,
                ReadError::Denied,
            ),
        ] {
            let result = Download::start(
                mode,
                grant(&source, purpose, range),
                NewFile::selected(&path).unwrap(),
                None,
            );
            assert_eq!(result.err(), Some(DownloadError::Read(denial)));
        }
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn a_withdrawn_resume_cannot_rehash_or_retire_the_other_writer() {
        let root = tempdir().unwrap();
        let source = source(ID);
        let mut a = start(&source, &root.path().join("left"));
        let mut b = start(&source, &root.path().join("right"));
        assert_eq!(a.advance_together(&mut b), (more(), more()));
        let paused = a.pause().unwrap();
        let stop = CancelToken::new();
        stop.cancel();
        let reader = grant(&source, ReadPurpose::Download, 0..SIZE);
        let child = reader.cancellation();
        assert_eq!(
            paused
                .resume_cancellable(ProfileMode::Normal, reader, &stop)
                .err(),
            Some(DownloadError::Read(ReadError::Revoked))
        );
        assert!(child.is_cancelled());
        assert!(matches!(
            b.advance(),
            Ok(DownloadStep::Saved { bytes: SIZE, .. })
        ));
        assert!(!root.path().join("left").exists());
        assert_eq!(root.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn a_normal_checkpoint_cannot_be_resumed_in_restricted_sessions() {
        let root = tempdir().unwrap();
        let source = source(ID);
        for mode in [ProfileMode::Private, ProfileMode::Safe] {
            let mut task = start(&source, &root.path().join("save"));
            assert_eq!(task.advance(), more());
            let paused = task.pause().unwrap();
            let result = paused.resume(mode, grant(&source, ReadPurpose::Download, 0..SIZE));
            assert_eq!(result.err(), Some(DownloadError::Read(ReadError::Denied)));
            assert_eq!(root.path().read_dir().unwrap().count(), 0);
        }
    }

    #[test]
    fn interrupt_and_regrant_only_the_same_revision_then_clear_the_source() {
        let root = tempdir().unwrap();
        let path = root.path().join("save");
        let source = source(ID);
        let mut task = start(&source, &path);
        let first = task.cancellation();
        assert_eq!(task.advance(), more());
        assert!(!path.exists());
        let paused = task.pause().unwrap();
        assert!(first.is_cancelled());
        let mut resumed = paused
            .resume(
                ProfileMode::Normal,
                grant(&source, ReadPurpose::Download, 0..SIZE),
            )
            .unwrap();
        assert!(matches!(
            resumed.advance(),
            Ok(DownloadStep::Saved { bytes: SIZE, .. })
        ));
        assert_eq!(resumed.advance(), Err(DownloadError::Closed));
        drop(resumed);
        source.revoke_all();
        drop(source);
        let saved = iris_base::fs_util::read_regular_file_bounded(&path, SIZE as usize)
            .unwrap()
            .unwrap();
        assert!(saved[..MAX_READ_BYTES].iter().all(|&b| b == 71));
        assert_eq!(&saved[MAX_READ_BYTES..], b"end");
        assert_eq!(root.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn equal_size_does_not_join_a_new_login_revision_representation_or_account() {
        let root = tempdir().unwrap();
        let path = root.path().join("save");
        let original = source(ID);
        for id in [
            ID,
            ResourceId { revision: 7, ..ID },
            ResourceId {
                representation: 9,
                ..ID
            },
            ResourceId { account: 10, ..ID },
            ResourceId { profile: 12, ..ID },
        ] {
            let mut task = start(&original, &path);
            assert_eq!(task.advance(), more());
            let next = source(id);
            let result = task.pause().unwrap().resume(
                ProfileMode::Normal,
                grant(&next, ReadPurpose::Download, 0..SIZE),
            );
            assert_eq!(result.err(), Some(DownloadError::Read(ReadError::Changed)));
            assert_eq!(root.path().read_dir().unwrap().count(), 0);
        }
    }

    #[test]
    fn no_store_blocks_sharing_and_retained_prefixes_but_not_an_authorized_save() {
        let root = tempdir().unwrap();
        let source = source(ID).no_store();
        let first = root.path().join("one");
        let second = root.path().join("two");
        let mut a = start(&source, &first);
        let mut b = start(&source, &second);
        assert!(SharedRead::new(&a, &b).is_none());
        assert_eq!(a.advance_together(&mut b), (more(), more()));
        assert_eq!(a.pause().err(), Some(DownloadError::NotResumable));
        assert!(matches!(b.advance(), Ok(DownloadStep::Saved { .. })));
        assert!(!first.exists());
        assert!(second.exists());
    }

    #[test]
    fn same_authority_can_share_while_each_reader_can_still_cancel() {
        let root = tempdir().unwrap();
        let source = source(ID);
        let mut a = start(&source, &root.path().join("one"));
        let mut b = start(&source, &root.path().join("two"));
        assert_eq!(a.advance_together(&mut b), (more(), more()));
        let block = SharedRead::new(&a, &b).unwrap();
        assert_eq!(block.reader.range(), MAX_READ_BYTES as u64..SIZE);
        a.cancellation().cancel();
        assert_eq!(block.reader.check(), Ok(()));
        b.cancellation().cancel();
        assert!(block.reader.cancellation().is_cancelled());
        let revoked = Err(DownloadError::Read(ReadError::Revoked));
        assert_eq!(a.advance_together(&mut b), (revoked, revoked));
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn no_store_never_cancels_a_transfer_with_one_active_reader() {
        let root = tempdir().unwrap();
        let source = source(ID);
        let left = start(&source, &root.path().join("one"));
        let right = start(&source, &root.path().join("two"));
        let group = SharedRead::new(&left, &right).unwrap();
        // Simulate the policy change after the request, before the body.
        // It forbids another combined read but cannot cancel a live save.
        let _source = source.no_store();
        assert_eq!(group.reader.check(), Err(ReadError::Denied));
        left.cancellation().cancel();
        assert!(!group.reader.cancellation().is_cancelled());
        assert!(!right.can_pause());
        right.cancellation().cancel();
        assert!(group.reader.cancellation().is_cancelled());
    }

    #[test]
    fn one_reader_can_finish_after_another_cancels_and_unrelated_reads_do_not_share() {
        let root = tempdir().unwrap();
        let first = root.path().join("one");
        let second = root.path().join("two");
        let source_a = source(ID);
        let source_b = source(ID);
        let mut a = start(&source_a, &first);
        let mut b = start(&source_a, &second);
        let unrelated = start(&source_b, &root.path().join("other"));
        assert!(SharedRead::new(&a, &unrelated).is_none());
        assert_eq!(a.advance(), more());
        assert!(SharedRead::new(&a, &b).is_none());
        assert_eq!(b.advance(), more());
        a.cancel();
        let (left, right) = a.advance_together(&mut b);
        assert_eq!(left, Err(DownloadError::Closed));
        assert!(matches!(right, Ok(DownloadStep::Saved { .. })));
        assert!(!first.exists());
        assert!(second.exists());
    }

    #[test]
    fn withdrawal_before_the_final_read_clears_the_unpublished_file() {
        let root = tempdir().unwrap();
        let source = source(ID);
        let mut task = start(&source, &root.path().join("save"));
        assert_eq!(task.advance(), more());
        source.revoke_all();
        assert_eq!(task.advance(), Err(DownloadError::Read(ReadError::Revoked)));
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn changed_or_incomplete_responses_cannot_reuse_the_confirmed_prefix() {
        let root = tempdir().unwrap();
        let path = root.path().join("save");
        let source = source(ID);
        for response in [
            Err(ReadError::Changed),
            Err(ReadError::InvalidResponse),
            Ok(&b"ab"[..]),
        ] {
            let mut task = start(&source, &path);
            assert_eq!(task.advance(), more());
            assert!(matches!(
                task.advance_with(Some(&mut RangeReply::new(response))),
                Err(DownloadError::Read(
                    ReadError::Changed | ReadError::InvalidResponse
                ))
            ));
            assert_eq!(task.advance(), Err(DownloadError::Closed));
            assert_eq!(root.path().read_dir().unwrap().count(), 0);
        }
    }

    #[test]
    fn an_outage_waits_at_the_confirmed_offset_until_a_new_policy_forbids_reuse() {
        let root = tempdir().unwrap();
        let source = source(ID);
        let mut task = start(&source, &root.path().join("save"));
        assert_eq!(task.advance(), more());
        assert_eq!(
            task.advance_with(Some(&mut RangeReply::new(Err(ReadError::Transport)))),
            Err(DownloadError::WaitingForNetwork)
        );
        let paused = task.pause().unwrap();
        let source = source.no_store();
        let result = paused.resume(
            ProfileMode::Normal,
            grant(&source, ReadPurpose::Download, 0..SIZE),
        );
        assert_eq!(result.err(), Some(DownloadError::NotResumable));
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn a_resumed_prefix_stops_before_the_next_request_if_another_reader_forbids_reuse() {
        let root = tempdir().unwrap();
        let source = source(ID);
        let mut task = start(&source, &root.path().join("chosen"));
        assert_eq!(task.advance(), more());
        let paused = task.pause().unwrap();
        // Bytes are adequate for in-session pause, but have no durable origin.
        assert!(!paused.can_retain());
        let mut resumed = paused
            .resume(
                ProfileMode::Normal,
                grant(&source, ReadPurpose::Download, 0..SIZE),
            )
            .unwrap();
        let _source = source.no_store();
        assert_eq!(resumed.advance(), Err(DownloadError::NotResumable));
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn saved_receipt_matches_the_promised_digest_and_releases_the_source() {
        let root = tempdir().unwrap();
        let path = root.path().join("abc");
        let bytes: Arc<[u8]> = Arc::from(&b"abc"[..]);
        let observer = Arc::downgrade(&bytes);
        let reader = grant(
            &ReadSource::from_bytes(ID, bytes),
            ReadPurpose::Download,
            0..3,
        );
        let hash = [
            0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
            0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
            0xf2, 0x00, 0x15, 0xad,
        ];
        let mut task = Download::start(
            ProfileMode::Normal,
            reader,
            NewFile::selected(&path).unwrap(),
            Some(hash),
        )
        .unwrap();
        assert_eq!(
            task.advance(),
            Ok(DownloadStep::Saved {
                bytes: 3,
                sha256: hash
            })
        );
        assert!(observer.upgrade().is_none());
        task.cancel();
        assert_eq!(
            iris_base::fs_util::read_regular_file_bounded(&path, 3)
                .unwrap()
                .unwrap(),
            b"abc"
        );
    }
}
