//! This is a transient decoder input, never a download target. Only the
//! startup-owned private directory is eligible, even with a persistent DB.
use super::{Mode, format};
use crate::startup::Scope;
use gpui::Global;
use iris_app::resources::{
    MAX_READ_BYTES, ReadError, ReadHandle, ReadPurpose,
    hls::{MAX_VOD_BYTES, Vod},
};
use iris_base::fs_util::{
    FileStamp, is_symlink_or_reparse,
    new_file::{NewFile, PendingFile},
    open_regular_file,
};
use std::{io, path::PathBuf};

pub(in crate::ui::sources) const MAX_BYTES: u64 = 32 * 1024 * 1024;

pub(in crate::ui) struct SourceRoot(Option<Scratch>);
impl Global for SourceRoot {}

impl SourceRoot {
    pub(in crate::ui) fn capture(scope: &Scope) -> Self {
        Self(scope.source_root().and_then(Scratch::capture))
    }

    pub(super) fn for_window(&self, mode: Mode) -> Option<Scratch> {
        if mode != Mode::Normal {
            return None;
        }
        self.0.clone()
    }
}

#[derive(Clone)]
pub(super) struct Scratch {
    root: PathBuf,
    lock: FileStamp,
}

impl Scratch {
    pub(super) fn capture(root: PathBuf) -> Option<Self> {
        let lock = FileStamp::read(&root.join("session.lock")).ok()??;
        let scratch = Self { root, lock };
        scratch.check().ok()?;
        Some(scratch)
    }

    fn check(&self) -> io::Result<()> {
        let meta = self.root.symlink_metadata()?;
        if !self.root.is_absolute() || !meta.is_dir() || is_symlink_or_reparse(&meta) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        FileStamp::verify(&self.root.join("session.lock"), Some(&self.lock))
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Failure {
    Read(ReadError),
    Storage(io::ErrorKind),
    Format,
    Hls,
}

impl From<ReadError> for Failure {
    fn from(error: ReadError) -> Self {
        Self::Read(error)
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Storage(error.kind())
    }
}

impl Failure {
    pub(super) fn hls(error: ReadError) -> Self {
        match error {
            ReadError::InvalidResponse
            | ReadError::InvalidRange
            | ReadError::LimitExceeded
            | ReadError::Denied => Self::Hls,
            other => Self::Read(other),
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Read(ReadError::Changed | ReadError::InvalidResponse) => {
                "来源未确认同一版本和范围，已停止读取。请刷新后重试。"
            }
            Self::Read(ReadError::Transport) => "无法读取此来源。请检查网络和服务状态。",
            Self::Read(_) => "点播授权已失效或文件超出限制。请重新选择。",
            Self::Storage(io::ErrorKind::StorageFull) => "临时空间不足，已停止点播。",
            Self::Storage(_) => "无法核对或写入本次会话的临时目录，已停止点播。",
            Self::Hls => {
                "无法验证 HLS 清单或分片。仅支持同目录、按 SHA-256 命名且版本明确的有限 TS 点播，已停止读取。"
            }
            Self::Format => "仅支持标准 16 位 PCM WAV 和自含 MP4 音视频。无法播放此文件。",
        }
    }
}

pub(super) enum Grant {
    Single(ReadHandle),
    Hls(Box<Vod>),
}

impl Grant {
    pub(super) fn check(&self) -> Result<(), ReadError> {
        match self {
            Self::Single(file) => file.check(),
            Self::Hls(vod) => vod.check(),
        }
    }

    pub(super) fn revoke(&self) {
        match self {
            Self::Single(file) => file.revoke(),
            Self::Hls(vod) => vod.cancel(),
        }
    }
}

pub(super) struct Input {
    pub(super) grant: Grant,
    pub(super) stage: PendingFile,
    pub(super) path: PathBuf,
    stamp: FileStamp,
}

impl Input {
    pub(super) fn check(&self) -> Result<(), Failure> {
        self.grant.check()?;
        self.stage.check()?;
        FileStamp::verify(&self.path, Some(&self.stamp))?;
        self.grant.check()?;
        Ok(())
    }
}

pub(super) fn prepare(root: Scratch, grant: ReadHandle) -> Result<Input, Failure> {
    grant.check()?;
    let size = grant.size();
    if !matches!(size, 1..=MAX_BYTES) {
        return Err(ReadError::LimitExceeded.into());
    }
    if grant.purpose() != ReadPurpose::Open
        || grant.range() != (0..size)
        || grant.cacheable()
        || grant.identity().account != 0
    {
        return Err(ReadError::Denied.into());
    }
    let mut stage = create(&root, size)?;
    while stage.confirmed() < size {
        stage.check()?;
        let offset = stage.confirmed();
        let length = (size - offset).min(MAX_READ_BYTES as u64) as usize;
        let bytes = grant.read_at(offset, length)?;
        if offset == 0 && !format::header(&bytes) {
            return Err(Failure::Format);
        }
        grant.check()?;
        stage.append(&bytes)?;
    }
    finish(root, stage, Grant::Single(grant), size)
}

pub(super) fn prepare_vod(root: Scratch, vod: Box<Vod>) -> Result<Input, Failure> {
    vod.check()?;
    let size = vod.total_bytes();
    if !(1..=MAX_VOD_BYTES as u64).contains(&size) {
        return Err(Failure::Hls);
    }
    let mut stage = create(&root, size)?;
    // Vod::read verifies the content hash, exact TS structure and program
    // of every segment. Neither a manifest nor unchecked bytes reach disk.
    let bytes = vod.read().map_err(Failure::hls)?;
    if bytes.len() as u64 != size {
        return Err(Failure::Hls);
    }
    for chunk in bytes.chunks(MAX_READ_BYTES) {
        vod.check()?;
        stage.check()?;
        stage.append(chunk)?;
    }
    drop(bytes);
    finish(root, stage, Grant::Hls(vod), size)
}

fn create(root: &Scratch, size: u64) -> Result<PendingFile, Failure> {
    root.check()?;
    // This reserved leaf must remain absent. The random sibling lives only
    // for the pending stage and is never published, moved or checkpointed.
    let destination = NewFile::selected(&root.root.join(".source-playback"))?;
    root.check()?;
    Ok(destination.stage(size, None)?)
}

fn finish(
    root: Scratch,
    mut stage: PendingFile,
    grant: Grant,
    size: u64,
) -> Result<Input, Failure> {
    let (path, stamp) = stage.verified_input(|| grant.check().is_ok())?;
    let path = path.to_owned();
    grant.check()?;
    let mut file = open_regular_file(&path)?
        .ok_or(io::ErrorKind::NotFound)
        .map_err(Failure::Storage)?;
    if FileStamp::from_file(&file, &file.metadata()?)? != stamp {
        return Err(ReadError::Changed.into());
    }
    grant.check()?;
    if matches!(grant, Grant::Single(_)) && !format::supported(&mut file, size) {
        return Err(Failure::Format);
    }
    root.check()?;
    let input = Input {
        grant,
        stage,
        path,
        stamp,
    };
    input.check()?;
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_normal_process_never_lends_its_session_to_another_window_mode() {
        let scope = Scope::acquire(Mode::Normal).unwrap();
        let root = SourceRoot::capture(&scope);
        assert!(root.for_window(Mode::Normal).is_some());
        assert!(root.for_window(Mode::Private).is_none());
        assert!(root.for_window(Mode::Safe).is_none());
        scope.finish().unwrap();
        assert!(root.for_window(Mode::Normal).unwrap().check().is_err());
        let private = Scope::acquire(Mode::Private).unwrap();
        assert!(
            SourceRoot::capture(&private)
                .for_window(Mode::Normal)
                .is_none()
        );
        private.finish().unwrap();
    }
}
