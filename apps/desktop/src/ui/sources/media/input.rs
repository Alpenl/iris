//! This is a transient decoder input, never a download target. Only the
//! startup-owned private directory is eligible, even with a persistent DB.
use super::{Mode, format};
use crate::startup::Scope;
use async_channel::{Receiver, Sender};
use gpui::Global;
use iris_app::resources::{
    MAX_READ_BYTES, ReadError, ReadHandle, ReadPurpose,
    hls::{LiveCursor, MAX_VOD_BYTES, Segments, SplitTracks},
};
use iris_base::fs_util::{
    FileStamp, is_symlink_or_reparse,
    new_file::{NewFile, PendingFile},
    open_regular_file,
};
use std::{io, path::PathBuf};

pub(in crate::ui::sources) const MAX_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui::sources) struct Progress {
    read: u64,
    total: u64,
}

impl Progress {
    pub(in crate::ui::sources) fn counts(self) -> (u64, u64) {
        (self.read, self.total)
    }

    pub(in crate::ui::sources) fn description(self, english: bool) -> String {
        match (self.read == self.total, english) {
            (true, true) => format!(
                "Read {} bytes; verifying temporary file. Cancel cleans up this read.",
                self.total
            ),
            (true, false) => format!(
                "已读取 {} 字节，正在核对临时文件。取消会清理本次读取。",
                self.total
            ),
            (false, true) => format!(
                "Read {} / {} bytes. Cancel cleans up this temporary file.",
                self.read, self.total
            ),
            (false, false) => format!(
                "已读取 {} / {} 字节。取消会清理本次临时文件。",
                self.read, self.total
            ),
        }
    }
}

pub(in crate::ui) struct SourceRoot(Option<Scratch>);
impl Global for SourceRoot {}

impl SourceRoot {
    pub(in crate::ui) fn capture(scope: &Scope) -> Self {
        Self(scope.source_root().and_then(Scratch::capture))
    }

    pub(in crate::ui::sources) fn for_window(&self, mode: Mode) -> Option<Scratch> {
        if mode != Mode::Normal {
            return None;
        }
        self.0.clone()
    }
}

#[derive(Clone)]
pub(in crate::ui::sources) struct Scratch {
    root: PathBuf,
    lock: FileStamp,
    updates: Option<Sender<Progress>>,
}

impl Scratch {
    pub(super) fn capture(root: PathBuf) -> Option<Self> {
        let lock = FileStamp::read(&root.join("session.lock")).ok()??;
        let scratch = Self {
            root,
            lock,
            updates: None,
        };
        scratch.check().ok()?;
        Some(scratch)
    }

    /// The UI can fall behind without delaying an HTTP read, growing a queue
    /// or letting another window receive the previous selection's progress.
    pub(super) fn monitored(mut self) -> (Self, Receiver<Progress>) {
        let (send, recv) = async_channel::bounded(1);
        self.updates = Some(send);
        (self, recv)
    }

    fn report(&self, read: u64, total: u64) {
        if let Some(send) = &self.updates {
            let _ = send.force_send(Progress { read, total });
        }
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui::sources) enum Failure {
    Read(ReadError),
    Storage(io::ErrorKind),
    Format,
    Hls,
    Split,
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

    pub(in crate::ui::sources) fn message(self, english: bool) -> &'static str {
        if english {
            match self {
                Self::Read(ReadError::Changed | ReadError::InvalidResponse) => {
                    "Source did not confirm the same revision and byte range. Refresh and try again."
                }
                Self::Read(ReadError::Transport) => {
                    "Could not read from this source. Check your network and service status."
                }
                Self::Read(_) => {
                    "Playback authorization expired or file exceeds limits. Select again."
                }
                Self::Storage(io::ErrorKind::StorageFull) => {
                    "Not enough temporary disk space. Playback stopped."
                }
                Self::Storage(_) => {
                    "Could not verify or write to this session's temporary directory. Playback stopped."
                }
                Self::Hls => {
                    "Could not verify the HLS manifest or segments. Only bounded same-directory SHA-256 TS streams with strong revisions are supported."
                }
                Self::Split => {
                    "Split verification failed. Use same-folder video-only MP4 and single-track M4A or PCM WAV with matching digests, up to 16 MiB total."
                }
                Self::Format => {
                    "Only standard 16-bit PCM WAV and self-contained MP4 media are supported."
                }
            }
        } else {
            match self {
                Self::Read(ReadError::Changed | ReadError::InvalidResponse) => {
                    "来源未确认同一版本和范围，已停止读取。请刷新后重试。"
                }
                Self::Read(ReadError::Transport) => "无法读取此来源。请检查网络和服务状态。",
                Self::Read(_) => "点播授权已失效或文件超出限制。请重新选择。",
                Self::Storage(io::ErrorKind::StorageFull) => "临时空间不足，已停止点播。",
                Self::Storage(_) => "无法核对或写入本次会话的临时目录，已停止点播。",
                Self::Hls => {
                    "无法验证 HLS 清单或分片。仅支持同目录、按 SHA-256 命名且版本明确的有界 TS 流，已停止读取。"
                }
                Self::Split => {
                    "分轨校验未通过。需要同目录、摘要匹配的单视频 MP4 和单音轨 M4A 或 PCM WAV，合计不超过 16 MiB。"
                }
                Self::Format => "仅支持标准 16 位 PCM WAV 和自含 MP4 音视频。无法播放此文件。",
            }
        }
    }
}

pub(super) struct Pair {
    pub tracks: SplitTracks,
    stage: PendingFile,
    pub audio: PathBuf,
    stamp: FileStamp,
}

pub(super) enum Grant {
    #[cfg(feature = "devtools")]
    Offline(std::sync::Arc<iris_app::resources::archive::Archive>),
    Split(Box<Pair>),
    Single(ReadHandle),
    Photo(ReadHandle),
    Hls {
        group: Box<Segments>,
        live: Option<(iris_media::LiveStream, Option<Box<super::playlist::Feed>>)>,
    },
}

impl Grant {
    pub(super) fn check(&self) -> Result<(), ReadError> {
        match self {
            #[cfg(feature = "devtools")]
            Self::Offline(archive) => archive.is_active().then_some(()).ok_or(ReadError::Revoked),
            Self::Single(file) | Self::Photo(file) => file.check(),
            Self::Hls { group, .. } => group.check(),
            Self::Split(pair) => pair.tracks.check(),
        }
    }

    pub(super) fn revoke(&self) {
        match self {
            #[cfg(feature = "devtools")]
            Self::Offline(archive) => archive.cancel(),
            Self::Single(file) | Self::Photo(file) => file.revoke(),
            Self::Split(pair) => pair.tracks.cancel(),
            Self::Hls { group, live } => {
                group.cancel();
                if let Some((stream, _)) = live {
                    stream.cancel();
                }
            }
        }
    }
}

pub(in crate::ui::sources) struct Input {
    pub(super) grant: Grant,
    pub(super) stage: PendingFile,
    pub(in crate::ui::sources) path: PathBuf,
    stamp: FileStamp,
    session: Scratch,
}

impl Input {
    pub(super) fn check(&self) -> Result<(), Failure> {
        self.grant.check()?;
        self.session.check()?;
        self.stage.check()?;
        FileStamp::verify(&self.path, Some(&self.stamp))?;
        if let Grant::Split(pair) = &self.grant {
            pair.stage.check()?;
            FileStamp::verify(&pair.audio, Some(&pair.stamp))?;
        }
        self.grant.check()?;
        Ok(())
    }
}

pub(in crate::ui::sources) fn prepare(root: Scratch, grant: ReadHandle) -> Result<Input, Failure> {
    stage_file(root, grant, false)
}

pub(in crate::ui::sources) fn prepare_photo(
    root: Scratch,
    grant: ReadHandle,
) -> Result<Input, Failure> {
    if grant.size() > crate::ui::sources::MAX_REMOTE_THUMBNAIL_BYTES {
        return Err(Failure::Format);
    }
    stage_file(root, grant, true)
}

fn stage_file(root: Scratch, grant: ReadHandle, photo: bool) -> Result<Input, Failure> {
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
        root.check()?;
        stage.check()?;
        let offset = stage.confirmed();
        let length = (size - offset).min(MAX_READ_BYTES as u64) as usize;
        let bytes = grant.read_at(offset, length)?;
        root.check()?;
        if offset == 0 && !photo && !format::header(&bytes) {
            return Err(Failure::Format);
        }
        grant.check()?;
        stage.append(&bytes)?;
        root.report(stage.confirmed(), size);
    }
    finish(
        root,
        stage,
        if photo {
            Grant::Photo(grant)
        } else {
            Grant::Single(grant)
        },
        size,
    )
}

pub(super) fn prepare_split(
    root: Scratch,
    tracks: SplitTracks,
    video_digest: String,
    audio_digest: String,
) -> Result<Input, Failure> {
    let total = tracks.total_bytes();
    root.check()?;
    let bytes = tracks.read_verified(&video_digest, &audio_digest, || {
        root.check().map_err(|_| ReadError::Revoked)
    });
    root.check()?;
    let (mut video, mut audio) = bytes.map_err(|error| match error {
        ReadError::Changed | ReadError::InvalidResponse => Failure::Split,
        _ => error.into(),
    })?;
    let size = video.len() as u64;
    let length = audio.len() as u64;
    if format::inspect(&mut io::Cursor::new(&mut video), size) != Some(format::Tracks::Video)
        || format::inspect(&mut io::Cursor::new(&mut audio), length) != Some(format::Tracks::Audio)
    {
        return Err(Failure::Split);
    }
    let write = |bytes: &[u8], base: u64| -> Result<PendingFile, Failure> {
        let mut stage = create(&root, bytes.len() as u64)?;
        for chunk in bytes.chunks(MAX_READ_BYTES) {
            tracks.check()?;
            root.check()?;
            stage.check()?;
            stage.append(chunk)?;
            root.report(base + stage.confirmed(), total);
        }
        Ok(stage)
    };
    let stage = write(&video, 0)?;
    let mut second = write(&audio, size)?;
    let (path, stamp) = second.verified_input(|| tracks.check().is_ok())?;
    let audio = path.to_owned();
    let pair = Pair {
        tracks,
        stage: second,
        audio,
        stamp,
    };
    finish(root, stage, Grant::Split(Box::new(pair)), size)
}

pub(super) fn prepare_segments(root: Scratch, group: Box<Segments>) -> Result<Input, Failure> {
    group.check()?;
    let size = group.total_bytes();
    if !(1..=MAX_VOD_BYTES as u64).contains(&size) {
        return Err(Failure::Hls);
    }
    let mut stage = create(&root, size)?;
    let available = || root.check().is_ok() && stage.check().is_ok();
    let verified = |n| root.report(n, size);
    let result = if group.is_live() {
        LiveCursor::start(&group, available, verified).map(|(cursor, bytes)| (Some(cursor), bytes))
    } else {
        group
            .read_checked(available, verified)
            .map(|bytes| (None, bytes))
    };
    root.check()?;
    stage.check()?;
    let (cursor, bytes) = result.map_err(Failure::hls)?;
    if bytes.len() as u64 != size {
        return Err(Failure::Hls);
    }
    // Only the approved initial window is staged. Follow-up bytes stay in
    // the bounded decoder pipe. The manifest itself is never a decoder input.
    for chunk in bytes.chunks(MAX_READ_BYTES) {
        group.check()?;
        root.check()?;
        stage.check()?;
        stage.append(chunk)?;
    }
    let live = cursor.map(|cursor| {
        let (stream, writer) = iris_media::LiveStream::channel(bytes);
        (
            stream,
            Some(Box::new(super::playlist::Feed { cursor, writer })),
        )
    });
    finish(root, stage, Grant::Hls { group, live }, size)
}

#[cfg(feature = "devtools")]
pub(super) struct Offline {
    pub input: Input,
    pub subtitle: Option<iris_media::SubtitleTrack>,
    pub summary: iris_app::resources::hls::offline::Summary,
}

#[cfg(feature = "devtools")]
pub(super) fn prepare_offline(
    root: Scratch,
    archive: std::sync::Arc<iris_app::resources::archive::Archive>,
) -> Result<Offline, Failure> {
    root.check()?;
    let replay = iris_app::resources::hls::offline::verify(&archive)?;
    let subtitle = replay
        .subtitle
        .as_deref()
        .map(|text| iris_media::SubtitleTrack::parse("vtt", text).ok_or(Failure::Hls))
        .transpose()?;
    let size = replay.media.len() as u64;
    let mut stage = create(&root, size)?;
    for chunk in replay.media.chunks(MAX_READ_BYTES) {
        archive.check()?;
        root.check()?;
        stage.append(chunk)?;
    }
    archive.check()?;
    let input = finish(root, stage, Grant::Offline(archive), size)?;
    Ok(Offline {
        input,
        subtitle,
        summary: replay.summary,
    })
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
    mut root: Scratch,
    mut stage: PendingFile,
    grant: Grant,
    size: u64,
) -> Result<Input, Failure> {
    // The worker must close its progress channel even on success. The
    // retained input owns only the session identity during playback.
    root.updates = None;
    root.check()?;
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
        session: root,
    };
    input.check()?;
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_session() -> (tempfile::TempDir, Scratch) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::write(path.join("session.lock"), b"original").unwrap();
        (temp, Scratch::capture(path).unwrap())
    }

    fn audio(size: usize) -> ReadHandle {
        use iris_app::resources::{ReadSource, ResourceId};
        use std::time::{Duration, Instant};
        let data = u32::try_from(size - 44).unwrap();
        let mut pcm = b"RIFF".to_vec();
        pcm.extend((data + 36).to_le_bytes());
        pcm.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data");
        pcm.extend(data.to_le_bytes());
        pcm.resize(size, 0);
        let source = ReadSource::from_bytes(
            ResourceId {
                profile: 17,
                account: 0,
                source: 5,
                object: 4,
                revision: 1,
                representation: 0,
            },
            pcm.into(),
        )
        .no_store();
        source
            .grant(
                ReadPurpose::Open,
                0..size as u64,
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap()
    }

    #[test]
    fn a_busy_frontend_retains_only_the_latest_range_and_closes_before_playback() {
        let (_temp, root) = temporary_session();
        let (root, updates) = root.monitored();
        let size = 2 * MAX_READ_BYTES + 44;
        let input = prepare(root, audio(size)).unwrap();
        assert_eq!(updates.len(), 1);
        let last = updates.try_recv().unwrap();
        assert_eq!(
            last,
            Progress {
                read: size as u64,
                total: size as u64
            }
        );
        assert!(last.description(false).contains("核对临时文件"));
        assert!(last.description(true).contains("verifying temporary file"));
        assert!(updates.is_closed());
        assert!(input.check().is_ok());
    }

    #[test]
    fn progress_and_failure_messages_are_localized_in_chinese_and_english() {
        let partial = Progress {
            read: 512,
            total: 1024,
        };
        assert_eq!(
            partial.description(false),
            "已读取 512 / 1024 字节。取消会清理本次临时文件。"
        );
        assert_eq!(
            partial.description(true),
            "Read 512 / 1024 bytes. Cancel cleans up this temporary file."
        );
        for fail in [
            Failure::Read(ReadError::Changed),
            Failure::Read(ReadError::InvalidResponse),
            Failure::Read(ReadError::Transport),
            Failure::Read(ReadError::Revoked),
            Failure::Storage(io::ErrorKind::StorageFull),
            Failure::Storage(io::ErrorKind::PermissionDenied),
            Failure::Hls,
            Failure::Split,
            Failure::Format,
        ] {
            assert!(!fail.message(false).is_empty());
            assert!(fail.message(true).is_ascii());
            assert!(!fail.message(true).contains(['/', '\\']));
        }
    }

    #[test]
    fn a_retired_session_cannot_lend_an_already_staged_file_to_a_delayed_attach() {
        let (temp, root) = temporary_session();
        let input = prepare(root, audio(128)).unwrap();
        input.check().unwrap();
        std::fs::write(temp.path().join("session.lock"), b"replacement").unwrap();
        assert!(matches!(input.check(), Err(Failure::Storage(_))));
        let path = input.path.clone();
        drop(input);
        assert!(!path.exists());
        assert_eq!(
            std::fs::read(temp.path().join("session.lock")).unwrap(),
            b"replacement"
        );
    }

    #[test]
    fn a_retired_session_stops_before_the_next_range_and_drops_the_private_stage() {
        use crate::ui::sources::session::tests::{exchange_bytes, listener, save::select_at};
        let (temp, root) = temporary_session();
        let (root, updates) = root.monitored();
        let (server, review) = listener();
        let size = MAX_READ_BYTES as u64 + 44;
        let (mut session, _) = select_at(&server, review, 7, size, "v1");
        let file = session.open(0).unwrap();
        let grant = file
            .source
            .grant(ReadPurpose::Open, 0..size, file.expires)
            .unwrap();
        let first = format!("0-{}", MAX_READ_BYTES - 1);
        let mut reply = format!("HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nContent-Range: bytes {first}/{size}\r\nContent-Length: {MAX_READ_BYTES}\r\nCache-Control: no-store\r\n\r\n").into_bytes();
        reply.extend(audio(size as usize).read_at(0, MAX_READ_BYTES).unwrap());
        let result = exchange_bytes(
            &server,
            &first,
            &reply,
            || {
                std::fs::write(temp.path().join("session.lock"), b"replacement").unwrap();
            },
            || prepare(root, grant),
        );
        assert!(matches!(result, Err(Failure::Storage(_))));
        assert!(updates.is_closed() && updates.is_empty());
        assert_eq!(temp.path().read_dir().unwrap().count(), 1);
    }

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
