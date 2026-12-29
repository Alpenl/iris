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

pub(super) async fn rate(
    profile: ProfileClient,
    history: Arc<Mutex<MarkHistory>>,
    row: Candidate,
    stamp: FileStamp,
    seen: MarkSnapshot,
    rating: u8,
    job: Job,
) -> Result<MarkSnapshot, &'static str> {
    if job.marks.is_none() || rating > 5 || seen.media() != row.media() {
        return Err(STOPPED);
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
            history
                .set(db, seen, Mark::Rating(rating))
                .map_err(|_| "评分已更改或写入失败。请重新读取后再试。")
        })
        .map_err(|_| BUSY)?
        .recv()
        .await
        .map_err(|_| BUSY)?
}
