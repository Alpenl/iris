//! Selection retains the host's evidence. Only the explicit viewer action
//! creates a reader, which opens the original object on the runner's worker.
//! Authorized remote selections read through `RenewingReader` for bounded
//! short-lease renewal without exposing URLs or credentials to viewer plugins.
use super::{CHANGED, Result};
use crate::startup;
use iris_app::resources::{
    ReadError, ReadHandle, ReadPurpose, ReadSource, ResourceId, related::RenewingReader,
};
use iris_base::{
    fs_util::{FileStamp, open_regular_file, selected_file::SelectedFile},
    rt::{CancelCallbackRegistration, CancelToken},
};
use iris_plugin_host::{
    catalog::viewers::{Directory, Input},
    grants::Scope,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const INVALID: &str = "文件不可用或身份无法核对。请返回来源重新选择。";
const RENEW_SLICE: Duration = Duration::from_secs(120);
const RENEW_MARGIN: Duration = Duration::from_secs(15);
const MAX_RENEWALS: usize = 16;

pub(super) enum Origin {
    Local(PathBuf),
    Authorized(ReadSource, String),
}

pub(super) fn extension(path: &Path) -> Option<String> {
    path.extension()?
        .to_str()
        .filter(|s| {
            (1..=16).contains(&s.len()) && s.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
        .map(str::to_owned)
}

#[derive(Clone)]
pub(super) struct Local {
    path: PathBuf,
    stamp: FileStamp,
}

impl Local {
    /// Keep a separate bookmark for each explicitly selected original. File
    /// numbers can be recycled, and distinct hard links share a number.
    pub(super) fn reading_id(&self, profile: u64, package: &[u8; 32]) -> Option<[u8; 32]> {
        let (volume, object) = self.stamp.object_id()?;
        if profile == 0 || volume == 0 || object == 0 {
            return None;
        }
        Some(iris_base::fs_util::new_file::checkpoint_digest(&[
            b"iris/reading/v1",
            std::env::consts::OS.as_bytes(),
            &profile.to_le_bytes(),
            self.path.as_os_str().as_encoded_bytes(),
            &volume.to_le_bytes(),
            &object.to_le_bytes(),
            package,
        ]))
    }

    pub(super) fn file_id(&self, profile: u64) -> Option<[u8; 32]> {
        let (volume, object) = self.stamp.object_id()?;
        if profile == 0 || volume == 0 || object == 0 {
            return None;
        }
        Some(iris_base::fs_util::new_file::checkpoint_digest(&[
            b"iris/reading-file/v1",
            std::env::consts::OS.as_bytes(),
            &profile.to_le_bytes(),
            self.path.as_os_str().as_encoded_bytes(),
            &volume.to_le_bytes(),
            &object.to_le_bytes(),
        ]))
    }

    pub(super) fn revision_digest(&self) -> [u8; 32] {
        iris_base::fs_util::new_file::checkpoint_digest(&[
            b"iris/reading-rev/v1",
            &self.stamp.revision_key(),
        ])
    }

    pub(super) fn revision(&self) -> FileStamp {
        self.stamp
    }

    pub(super) fn verify(&self) -> Result<()> {
        if startup::resolve_local(&self.path).as_deref() != Some(self.path.as_path()) {
            return Err(CHANGED);
        }
        FileStamp::verify(&self.path, Some(&self.stamp)).map_err(|_| CHANGED)
    }

    pub(super) fn open_read_source(&self, id: ResourceId) -> Result<Arc<ReadSource>> {
        self.verify()?;
        let file = open_regular_file(&self.path)
            .map_err(|_| CHANGED)?
            .ok_or(CHANGED)?;
        let file = SelectedFile::new(file).map_err(|_| CHANGED)?;
        if file.stamp() != self.stamp {
            return Err(CHANGED);
        }
        let source = ReadSource::from_file(id, file)
            .map_err(|_| CHANGED)?
            .no_store();
        self.verify()?;
        Ok(Arc::new(source))
    }
}

#[derive(Clone)]
enum Evidence {
    Local(Local),
    Authorized(Arc<ReadSource>),
}

pub(super) struct Prepared {
    id: ResourceId,
    size: u64,
    title: String,
    evidence: Evidence,
    extension: Option<String>,
}

impl Origin {
    /// Worker only. The native local row already belongs to an explicit user
    /// selection. The object ID cannot replace the full revision stamp.
    pub(super) fn prepare(self, profile: u64, view: u64) -> Result<Prepared> {
        if profile == 0 || view == 0 {
            return Err(CHANGED);
        }
        match self {
            Self::Local(path) => {
                if !path.is_absolute()
                    || startup::resolve_local(&path).as_deref() != Some(path.as_path())
                {
                    return Err(INVALID);
                }
                let stamp = FileStamp::read(&path)
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty())
                    .ok_or(INVALID)?;
                let (source, object) = stamp.object_id().ok_or(INVALID)?;
                let title = startup::file_title(&path);
                let extension = extension(&path);
                Ok(Prepared {
                    id: ResourceId {
                        profile,
                        account: 0,
                        source,
                        object,
                        revision: view,
                        representation: 0,
                    },
                    size: stamp.len(),
                    title,
                    extension,
                    evidence: Evidence::Local(Local { path, stamp }),
                })
            }
            Self::Authorized(source, title) => {
                if source.profile_id() != profile || source.size() == 0 || source.is_revoked() {
                    return Err(CHANGED);
                }
                let extension = extension(Path::new(&title));
                Ok(Prepared {
                    id: *source.identity(),
                    size: source.size(),
                    title,
                    evidence: Evidence::Authorized(Arc::new(source.no_store())),
                    extension,
                })
            }
        }
    }
}

pub(super) struct Selection {
    pub(super) input: Input,
    pub(super) extension: Option<String>,
    title: String,
    _directory: Directory,
    _withdrawal: Option<CancelCallbackRegistration>,
    evidence: Evidence,
    handed_off: bool,
}

impl Prepared {
    pub(super) fn bind(
        self,
        scope: Scope,
        expires: Instant,
        cancel: &CancelToken,
    ) -> Result<Selection> {
        if cancel.is_cancelled() || Instant::now() >= expires {
            return Err(CHANGED);
        }
        if let Evidence::Authorized(source) = &self.evidence
            && source.is_revoked()
        {
            return Err(CHANGED);
        }
        let directory = Directory::new(scope, [self.id]).map_err(|_| CHANGED)?;
        let input = directory
            .open(self.id, self.size, expires)
            .map_err(|_| CHANGED)?;
        cancel.link(input.token()).map_err(|_| CHANGED)?;
        let withdrawal = if let Evidence::Authorized(source) = &self.evidence {
            let token = input.token().clone();
            Some(
                source
                    .on_revoke(move || {
                        token.cancel();
                    })
                    .map_err(|_| CHANGED)?,
            )
        } else {
            None
        };
        if !input.current() {
            return Err(CHANGED);
        }
        Ok(Selection {
            input,
            extension: self.extension,
            title: self.title,
            _directory: directory,
            _withdrawal: withdrawal,
            evidence: self.evidence,
            handed_off: false,
        })
    }
}

impl Selection {
    pub(super) fn title(&self) -> &str {
        &self.title
    }

    pub(super) fn take_authorized_source(&mut self) -> Option<Arc<ReadSource>> {
        if let Evidence::Authorized(source) = &self.evidence {
            if source.is_revoked() {
                return None;
            }
            self.handed_off = true;
            Some(Arc::clone(source))
        } else {
            None
        }
    }

    pub(super) fn reader(&self) -> Result<Reader> {
        self.reader_with_renewal(RENEW_MARGIN, RENEW_SLICE, MAX_RENEWALS)
    }

    pub(super) fn reader_with_renewal(
        &self,
        renew_margin: Duration,
        renew_slice: Duration,
        max_renewals: usize,
    ) -> Result<Reader> {
        if !self.input.current() {
            return Err(CHANGED);
        }
        if let Evidence::Authorized(source) = &self.evidence
            && source.is_revoked()
        {
            return Err(CHANGED);
        }
        Ok(Reader {
            id: *self.input.identity(),
            size: self.input.size(),
            evidence: self.evidence.clone(),
            expires: self.input.expires(),
            renew_margin,
            renew_slice,
            max_renewals,
            cancel: self.input.token().child().map_err(|_| CHANGED)?,
            state: None,
        })
    }

    pub(super) fn local(&self) -> Option<Local> {
        match &self.evidence {
            Evidence::Local(local) => Some(local.clone()),
            Evidence::Authorized(_) => None,
        }
    }

    pub(super) fn description(&self) -> String {
        let source = match &self.evidence {
            Evidence::Local(_) => "本地所选文件",
            Evidence::Authorized(_) => "来源中已选文件",
        };
        format!("{source} · {} 字节", self.input.size())
    }
}

enum ReaderState {
    Local {
        handle: Arc<ReadHandle>,
        _registration: CancelCallbackRegistration,
    },
    Authorized(RenewingReader),
}

/// One decision, one reader. Cancelling an invocation revokes its own handle
/// without cancelling the source session or another invocation.
/// Authorized remote selections are backed by `RenewingReader` for bounded
/// short-lease renewal while the source and invocation remain live.
pub(super) struct Reader {
    id: ResourceId,
    size: u64,
    evidence: Evidence,
    expires: Instant,
    renew_margin: Duration,
    renew_slice: Duration,
    max_renewals: usize,
    pub(super) cancel: CancelToken,
    state: Option<ReaderState>,
}

impl Reader {
    #[cfg(test)]
    pub(super) fn renewals(&self) -> usize {
        match &self.state {
            Some(ReaderState::Authorized(reader)) => reader.renewals(),
            _ => 0,
        }
    }

    #[cfg(test)]
    pub(super) fn is_active(&self) -> bool {
        match &self.state {
            Some(ReaderState::Authorized(reader)) => reader.is_active(),
            Some(ReaderState::Local { handle, .. }) => {
                !self.cancel.is_cancelled() && handle.check().is_ok()
            }
            None => self.verify().is_ok(),
        }
    }

    fn verify(&self) -> std::result::Result<(), ReadError> {
        if self.cancel.is_cancelled() {
            return Err(ReadError::Revoked);
        }
        if Instant::now() >= self.expires {
            return Err(ReadError::Expired);
        }
        match &self.evidence {
            Evidence::Local(local) => local.verify().map_err(|_| ReadError::Changed)?,
            Evidence::Authorized(source) => {
                if source.is_revoked() {
                    return Err(ReadError::Revoked);
                }
            }
        }
        Ok(())
    }

    fn grant_authorized(&self, source: &ReadSource) -> std::result::Result<ReadHandle, ReadError> {
        if self.cancel.is_cancelled() || source.is_revoked() {
            return Err(ReadError::Revoked);
        }
        let now = Instant::now();
        if now >= self.expires {
            return Err(ReadError::Expired);
        }
        if source.identity() != &self.id || source.size() != self.size {
            return Err(ReadError::Changed);
        }
        let slice_expires = (now + self.renew_slice).min(self.expires);
        let handle = source.grant(ReadPurpose::Open, 0..self.size, slice_expires)?;
        if handle.identity() != &self.id
            || handle.size() != self.size
            || handle.purpose() != ReadPurpose::Open
            || handle.range() != (0..self.size)
        {
            return Err(ReadError::Denied);
        }
        Ok(handle)
    }

    fn open_state(&self) -> std::result::Result<ReaderState, ReadError> {
        match &self.evidence {
            Evidence::Authorized(source) => {
                let handle = self.grant_authorized(source)?;
                let now = Instant::now();
                // Only use a proactive renewal margin when the current slice
                // ends strictly before the hard authorization deadline; if the
                // grant already covers all remaining time, avoid churn.
                let effective_margin = if now + self.renew_slice < self.expires {
                    self.renew_margin
                } else {
                    Duration::ZERO
                };
                let renewing = RenewingReader::new(
                    handle,
                    self.cancel.clone(),
                    effective_margin,
                    self.max_renewals,
                )?;
                Ok(ReaderState::Authorized(renewing))
            }
            Evidence::Local(local) => {
                let file = open_regular_file(&local.path)
                    .map_err(|_| ReadError::Changed)?
                    .ok_or(ReadError::Changed)?;
                let file = SelectedFile::new(file).map_err(|_| ReadError::Changed)?;
                if file.stamp() != local.stamp {
                    return Err(ReadError::Changed);
                }
                let source = Arc::new(ReadSource::from_file(self.id, file)?.no_store());
                if source.identity() != &self.id || source.size() != self.size {
                    return Err(ReadError::Changed);
                }
                let handle =
                    Arc::new(source.grant(ReadPurpose::Open, 0..self.size, self.expires)?);
                if handle.identity() != &self.id
                    || handle.size() != self.size
                    || handle.purpose() != ReadPurpose::Open
                    || handle.range() != (0..self.size)
                {
                    return Err(ReadError::Denied);
                }
                let revoke = Arc::clone(&handle);
                let registration = self
                    .cancel
                    .register_callback(Arc::new(move || revoke.revoke()))
                    .map_err(|_| ReadError::Revoked)?;
                Ok(ReaderState::Local {
                    handle,
                    _registration: registration,
                })
            }
        }
    }

    pub(super) fn read_at(
        &mut self,
        offset: u64,
        len: usize,
    ) -> std::result::Result<Vec<u8>, ReadError> {
        self.verify()?;
        if self.state.is_none() {
            self.state = Some(self.open_state()?);
        }
        let bytes = match self.state.as_mut().ok_or(ReadError::Denied)? {
            ReaderState::Local { handle, .. } => handle.read_at(offset, len)?,
            ReaderState::Authorized(renewing) => {
                let Evidence::Authorized(source) = &self.evidence else {
                    return Err(ReadError::Denied);
                };
                let renew_source = Arc::clone(source);
                let expected_id = self.id;
                let expected_size = self.size;
                let hard_expires = self.expires;
                let renew_slice = self.renew_slice;
                let view_cancel = self.cancel.clone();
                renewing.read_at(offset, len, move |resource_id| {
                    if view_cancel.is_cancelled() || renew_source.is_revoked() {
                        return Err(ReadError::Revoked);
                    }
                    let now = Instant::now();
                    if now >= hard_expires {
                        return Err(ReadError::Expired);
                    }
                    if resource_id != &expected_id
                        || renew_source.identity() != &expected_id
                        || renew_source.size() != expected_size
                    {
                        return Err(ReadError::Changed);
                    }
                    let next_expires = (now + renew_slice).min(hard_expires);
                    let next =
                        renew_source.grant(ReadPurpose::Open, 0..expected_size, next_expires)?;
                    if next.identity() != &expected_id
                        || next.size() != expected_size
                        || next.purpose() != ReadPurpose::Open
                        || next.range() != (0..expected_size)
                    {
                        return Err(ReadError::Denied);
                    }
                    Ok(next)
                })?
            }
        };
        self.verify()?;
        Ok(bytes)
    }
}

impl Drop for Selection {
    fn drop(&mut self) {
        if !self.handed_off
            && let Evidence::Authorized(source) = &self.evidence
        {
            source.revoke_all();
        }
    }
}
