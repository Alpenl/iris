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
    fs_util::{
        FileStamp, new_file::checkpoint_digest, open_regular_file, selected_file::SelectedFile,
    },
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
        .filter(|s| (1..=16).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(str::to_owned)
}

#[derive(Clone)]
pub(super) struct Local {
    path: PathBuf,
    stamp: FileStamp,
}

impl Local {
    fn identity_digest(
        &self,
        tag: &[u8],
        profile: u64,
        package: Option<&[u8; 32]>,
    ) -> Option<[u8; 32]> {
        let (volume, object) = self.stamp.object_id()?;
        if profile == 0 || volume == 0 || object == 0 {
            return None;
        }
        let (p_bytes, v_bytes, o_bytes) = (
            profile.to_le_bytes(),
            volume.to_le_bytes(),
            object.to_le_bytes(),
        );
        let os = std::env::consts::OS.as_bytes();
        let path = self.path.as_os_str().as_encoded_bytes();
        Some(match package {
            Some(pkg) => checkpoint_digest(&[tag, os, &p_bytes, path, &v_bytes, &o_bytes, pkg]),
            None => checkpoint_digest(&[tag, os, &p_bytes, path, &v_bytes, &o_bytes]),
        })
    }

    pub(super) fn reading_id(&self, profile: u64, package: &[u8; 32]) -> Option<[u8; 32]> {
        self.identity_digest(b"iris/reading/v1", profile, Some(package))
    }

    pub(super) fn file_id(&self, profile: u64) -> Option<[u8; 32]> {
        self.identity_digest(b"iris/reading-file/v1", profile, None)
    }

    pub(super) fn revision_digest(&self) -> [u8; 32] {
        checkpoint_digest(&[b"iris/reading-rev/v1", &self.stamp.revision_key()])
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

    fn open_verified_source(
        &self,
        id: ResourceId,
    ) -> std::result::Result<Arc<ReadSource>, ReadError> {
        let file = open_regular_file(&self.path)
            .map_err(|_| ReadError::Changed)?
            .ok_or(ReadError::Changed)?;
        let file = SelectedFile::new(file).map_err(|_| ReadError::Changed)?;
        if file.stamp() != self.stamp {
            return Err(ReadError::Changed);
        }
        Ok(Arc::new(ReadSource::from_file(id, file)?.no_store()))
    }

    pub(super) fn open_read_source(&self, id: ResourceId) -> Result<Arc<ReadSource>> {
        self.verify()?;
        let source = self.open_verified_source(id).map_err(|_| CHANGED)?;
        self.verify()?;
        Ok(source)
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
                    title: startup::file_title(&path),
                    extension: extension(&path),
                    evidence: Evidence::Local(Local { path, stamp }),
                })
            }
            Self::Authorized(source, title) => {
                if source.profile_id() != profile || source.size() == 0 || source.is_revoked() {
                    return Err(CHANGED);
                }
                Ok(Prepared {
                    id: *source.identity(),
                    size: source.size(),
                    extension: extension(Path::new(&title)),
                    title,
                    evidence: Evidence::Authorized(Arc::new(source.no_store())),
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
        if cancel.is_cancelled()
            || Instant::now() >= expires
            || matches!(&self.evidence, Evidence::Authorized(s) if s.is_revoked())
        {
            return Err(CHANGED);
        }
        let directory = Directory::new(scope, [self.id]).map_err(|_| CHANGED)?;
        let input = directory
            .open(self.id, self.size, expires)
            .map_err(|_| CHANGED)?;
        cancel.link(input.token()).map_err(|_| CHANGED)?;
        let withdrawal = match &self.evidence {
            Evidence::Authorized(source) => {
                let token = input.token().clone();
                Some(
                    source
                        .on_revoke(move || {
                            token.cancel();
                        })
                        .map_err(|_| CHANGED)?,
                )
            }
            Evidence::Local(_) => None,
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
        let Evidence::Authorized(source) = &self.evidence else {
            return None;
        };
        (!source.is_revoked()).then(|| {
            self.handed_off = true;
            Arc::clone(source)
        })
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
        if !self.input.current()
            || matches!(&self.evidence, Evidence::Authorized(s) if s.is_revoked())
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

fn verified_open_grant(
    source: &ReadSource,
    expected_id: &ResourceId,
    expected_size: u64,
    expires: Instant,
) -> std::result::Result<ReadHandle, ReadError> {
    if source.identity() != expected_id || source.size() != expected_size {
        return Err(ReadError::Changed);
    }
    let handle = source.grant(ReadPurpose::Open, 0..expected_size, expires)?;
    if handle.identity() != expected_id
        || handle.size() != expected_size
        || handle.purpose() != ReadPurpose::Open
        || handle.range() != (0..expected_size)
    {
        return Err(ReadError::Denied);
    }
    Ok(handle)
}

fn grant_authorized_slice(
    source: &ReadSource,
    cancel: &CancelToken,
    expected_id: &ResourceId,
    expected_size: u64,
    hard_expires: Instant,
    renew_slice: Duration,
) -> std::result::Result<ReadHandle, ReadError> {
    if cancel.is_cancelled() || source.is_revoked() {
        return Err(ReadError::Revoked);
    }
    let now = Instant::now();
    if now >= hard_expires {
        return Err(ReadError::Expired);
    }
    verified_open_grant(
        source,
        expected_id,
        expected_size,
        (now + renew_slice).min(hard_expires),
    )
}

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
            Evidence::Local(local) => local.verify().map_err(|_| ReadError::Changed),
            Evidence::Authorized(s) if s.is_revoked() => Err(ReadError::Revoked),
            Evidence::Authorized(_) => Ok(()),
        }
    }

    fn open_state(&self) -> std::result::Result<ReaderState, ReadError> {
        match &self.evidence {
            Evidence::Authorized(source) => {
                let handle = grant_authorized_slice(
                    source,
                    &self.cancel,
                    &self.id,
                    self.size,
                    self.expires,
                    self.renew_slice,
                )?;
                let margin = if Instant::now() + self.renew_slice < self.expires {
                    self.renew_margin
                } else {
                    Duration::ZERO
                };
                Ok(ReaderState::Authorized(RenewingReader::new(
                    handle,
                    self.cancel.clone(),
                    margin,
                    self.max_renewals,
                )?))
            }
            Evidence::Local(local) => {
                let source = local.open_verified_source(self.id)?;
                let handle = Arc::new(verified_open_grant(
                    &source,
                    &self.id,
                    self.size,
                    self.expires,
                )?);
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
                let (src, id, size, exp, slice, cancel) = (
                    Arc::clone(source),
                    self.id,
                    self.size,
                    self.expires,
                    self.renew_slice,
                    self.cancel.clone(),
                );
                renewing.read_at(offset, len, move |resource_id| {
                    if resource_id != &id {
                        return Err(ReadError::Changed);
                    }
                    grant_authorized_slice(&src, &cancel, &id, size, exp, slice)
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
