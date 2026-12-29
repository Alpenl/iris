//! One full-resolution background decode at a time, independent of the
//! playing queue and media keys. The left side reuses the visible frame.
use super::{BUSY, CHANGED, Job, STOPPED};
use crate::{profile::ProfileClient, startup};
use iris_base::fs_util::FileStamp;
use iris_data::{
    annotations::{MarkHistory, MarkSnapshot},
    library::LibraryIndex,
};
use iris_media::thumbnail::{self, Thumbnail};
use iris_plugin_host::culling::{Candidate, Mark};
use std::sync::{Arc, LazyLock, Mutex};

static SLOT: LazyLock<(async_channel::Sender<()>, async_channel::Receiver<()>)> =
    LazyLock::new(|| async_channel::bounded(1));

struct Decoder;
impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = SLOT.1.try_recv();
    }
}

pub(super) struct Ready {
    pub image: Thumbnail,
    pub marks: Option<MarkSnapshot>,
}

fn unchanged(row: &Candidate, stamp: FileStamp) -> bool {
    startup::resolve_local(row.path()).as_deref() == Some(row.path())
        && FileStamp::verify(row.path(), Some(&stamp)).is_ok()
}

pub(super) async fn load(
    profile: ProfileClient,
    row: Candidate,
    job: Job,
) -> Result<Ready, &'static str> {
    SLOT.0.send(()).await.map_err(|_| STOPPED)?;
    let _decoder = Decoder;
    job.check()?;
    let path = row.path();
    if startup::resolve_local(path).as_deref() != Some(path) {
        return Err(CHANGED);
    }
    let image = thumbnail::reference(path, &job.stop)
        .map_err(|_| "无法读取这张参考图。可重试或换一张。")?;
    job.check()?;
    if !unchanged(&row, image.revision) {
        return Err(CHANGED);
    }
    let verified = crate::library::resolve(&profile, path.to_owned(), job.stop.clone()).await?;
    if verified != Some(row.media()) {
        return Err(CHANGED);
    }
    job.check()?;
    let marks = if job.marks.is_some() {
        let current = job.clone();
        let key = row.media();
        Some(
            profile
                .submit(move |db| {
                    current.check()?;
                    db.photo_marks(key).map_err(|_| BUSY)
                })
                .map_err(|_| BUSY)?
                .recv()
                .await
                .map_err(|_| BUSY)??,
        )
    } else {
        None
    };
    job.check()?;
    if !unchanged(&row, image.revision) {
        return Err(CHANGED);
    }
    Ok(Ready { image, marks })
}

/// A single reversible edit belongs to this panel. Auto-advance may already
/// be showing a different photo. Never infer the edit target from that photo
/// or replay an earlier approval's history against a newly granted folder.
pub(super) struct Rating {
    row: Candidate,
    stamp: FileStamp,
    display: std::sync::Weak<super::Permit>,
    history: Arc<Mutex<MarkHistory>>,
    pub(super) snapshot: MarkSnapshot,
    pub(super) redo: bool,
    pub(super) other: u8,
}

impl Rating {
    pub(super) fn title(&self) -> String {
        startup::file_title(self.row.path())
    }

    pub(super) fn matches(&self, row: &Candidate) -> bool {
        self.row.media() == row.media() && self.row.path() == row.path()
    }

    pub(super) async fn set(
        profile: ProfileClient,
        row: Candidate,
        stamp: FileStamp,
        seen: MarkSnapshot,
        value: u8,
        job: Job,
    ) -> Result<(MarkSnapshot, Option<Box<Self>>), &'static str> {
        let display = Arc::downgrade(&job.display);
        let history = Arc::new(Mutex::new(MarkHistory::default()));
        let snapshot = rate(
            profile,
            history.clone(),
            row.clone(),
            stamp,
            seen,
            value,
            job,
        )
        .await?;
        let other = seen.value().rating();
        let changed = (other != snapshot.value().rating()).then(|| {
            Box::new(Self {
                row,
                stamp,
                display,
                history,
                snapshot,
                redo: false,
                other,
            })
        });
        Ok((snapshot, changed))
    }

    pub(super) async fn replay(
        mut self: Box<Self>,
        profile: ProfileClient,
        job: Job,
    ) -> Result<Box<Self>, &'static str> {
        job.check_origin(&self.display)?;
        let operation = if self.redo { Write::Redo } else { Write::Undo };
        let saved = write(
            profile,
            self.history.clone(),
            self.row.clone(),
            self.stamp,
            self.snapshot,
            operation,
            job,
        )
        .await?;
        self.other = self.snapshot.value().rating();
        self.snapshot = saved;
        self.redo = !self.redo;
        Ok(self)
    }
}

enum Write {
    Set(u8),
    Undo,
    Redo,
}

pub(super) async fn rate(
    profile: ProfileClient,
    history: Arc<Mutex<MarkHistory>>,
    row: Candidate,
    stamp: FileStamp,
    seen: MarkSnapshot,
    rating: u8,
    job: Job,
) -> Result<MarkSnapshot, &'static str> {
    write(profile, history, row, stamp, seen, Write::Set(rating), job).await
}

async fn write(
    profile: ProfileClient,
    history: Arc<Mutex<MarkHistory>>,
    row: Candidate,
    stamp: FileStamp,
    seen: MarkSnapshot,
    operation: Write,
    job: Job,
) -> Result<MarkSnapshot, &'static str> {
    if job.marks.is_none() || matches!(operation, Write::Set(6..)) || seen.media() != row.media() {
        return Err(STOPPED);
    }
    job.check()?;
    // Replays can target a photo that has long since left the right pane.
    // Reconfirm the file digest off the writer before checking the live stamp.
    if !unchanged(&row, stamp)
        || crate::library::resolve(&profile, row.path().to_owned(), job.stop.clone()).await?
            != Some(row.media())
    {
        return Err(CHANGED);
    }
    job.check()?;
    profile
        .submit(move |db| {
            job.check()?;
            let index = LibraryIndex::open(db).map_err(|_| BUSY)?;
            if index
                .view()
                .get(row.media())
                .and_then(|entry| row.photo().local_file(entry))
                .is_none_or(|file| file.object != stamp.object_id())
                || !unchanged(&row, stamp)
            {
                return Err(CHANGED);
            }
            let mut history = history.lock().map_err(|_| BUSY)?;
            job.check()?;
            match operation {
                Write::Set(rating) => history.set(db, seen, Mark::Rating(rating)),
                Write::Undo => history.undo(db),
                Write::Redo => history.redo(db),
            }
            .map_err(|_| "评分已更改或写入失败。请重新读取后再试。")
        })
        .map_err(|_| BUSY)?
        .recv()
        .await
        .map_err(|_| BUSY)?
}
