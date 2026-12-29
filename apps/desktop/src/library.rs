//! Local grants remain with the window. Hashing runs on a background executor,
//! outside the profile writer, and only confirmed entries reach the gallery.
mod directory;
pub(crate) mod lists;
pub(crate) mod relink;

use crate::{profile::ProfileClient, startup};
use directory::Directory;
use iris_app::{LocalBatch, OpenIntent, file_intent, resume::MediaKey};
use iris_base::{fs_util::FileStamp, rt::CancelToken};
use iris_data::library::{IndexError, LibraryIndex, Scan};
use std::{collections::HashMap, io::ErrorKind, path::PathBuf};

const BUSY: &str = "资料库暂不可用，请稍后重试";
const CHANGED: &str = "文件或资料库已更改，请重新选择";
const INTERRUPTED: &str = "已取消读取";

/// Owned by Inputs. Replacing a gesture or closing the window immediately
/// revokes the background reader and any queued, uncommitted publication.
#[derive(Default)]
pub(crate) struct Request(CancelToken);

impl Request {
    pub(crate) fn token(&self) -> CancelToken {
        self.0.clone()
    }

    pub(crate) fn owns(&self, token: &CancelToken) -> bool {
        self.0.same_token(token) && !token.is_cancelled()
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(crate) struct Prepared {
    index: LibraryIndex,
    scan: Scan,
    directory: Directory,
    cancel: CancelToken,
}

async fn snapshot(
    client: &ProfileClient,
    cancel: &CancelToken,
) -> Result<LibraryIndex, &'static str> {
    let token = cancel.clone();
    client
        .submit(move |db| {
            if token.is_cancelled() {
                return Err(INTERRUPTED);
            }
            LibraryIndex::open(db).map_err(|_| BUSY)
        })
        .map_err(|_| BUSY)?
        .recv()
        .await
        .map_err(|_| BUSY)?
}

/// Run on a background executor. Do not discover or grant sibling paths when
/// the user has opened only one file. Recheck the load on receipt of a key.
pub(crate) async fn resolve(
    client: &ProfileClient,
    path: PathBuf,
    cancel: CancelToken,
) -> Result<Option<MediaKey>, &'static str> {
    Ok(resolve_entry(client, path, cancel)
        .await?
        .map(|(_, key)| key))
}

pub(crate) async fn resolve_entry(
    client: &ProfileClient,
    path: PathBuf,
    cancel: CancelToken,
) -> Result<Option<(LibraryIndex, MediaKey)>, &'static str> {
    if cancel.is_cancelled() {
        return Err(INTERRUPTED);
    }
    if !path.is_absolute() || !startup::recheck_media(&path) {
        return Err(CHANGED);
    }
    let index = snapshot(client, &cancel).await?;
    let Some(found) = index.resolve_local(&path, &cancel).map_err(|_| CHANGED)? else {
        return Ok(None);
    };
    let token = cancel.clone();
    let key = client
        .submit(move |db| {
            if token.is_cancelled() {
                return Err(INTERRUPTED);
            }
            found.confirm(db).map_err(|_| CHANGED)
        })
        .map_err(|_| BUSY)?
        .recv()
        .await
        .map_err(|_| BUSY)??;
    if cancel.is_cancelled() {
        return Err(INTERRUPTED);
    }
    Ok(Some((index, key)))
}

/// Run on a background executor with exactly one directory picker response.
pub(crate) async fn prepare(
    client: &ProfileClient,
    selected: PathBuf,
    cancel: CancelToken,
) -> Result<Prepared, &'static str> {
    let index = snapshot(client, &cancel).await?;
    if cancel.is_cancelled() {
        return Err(INTERRUPTED);
    }
    let mut directory =
        Directory::selected(&selected).map_err(|_| "请重新选择可读取的本地文件夹")?;
    let path = directory.path().to_owned();
    let scan = index
        .revision()
        .scan_cancellable(&path, directory.files(&cancel), &cancel)
        .map_err(|error| match error {
            IndexError::File(ErrorKind::Interrupted) => INTERRUPTED,
            IndexError::File(ErrorKind::FileTooLarge) => "目录项目过多，单次最多检查 65,535 项",
            _ => "未能完整读取目录，请检查文件后重试",
        })?;
    Ok(Prepared {
        index,
        scan,
        directory,
        cancel,
    })
}

pub(crate) type PreviewStamps = HashMap<usize, FileStamp>;

pub(crate) struct GalleryBatch {
    pub batch: LocalBatch,
    pub keys: Vec<Option<MediaKey>>,
    pub stamps: PreviewStamps,
}

impl Prepared {
    /// Join the single-directory scan to the final sorted slots off the UI
    /// thread. Neither the path nor the version comes from a later reopen.
    pub(crate) async fn publish_gallery(
        self,
        client: &ProfileClient,
    ) -> Result<GalleryBatch, &'static str> {
        if self.cancel.is_cancelled() {
            return Err(INTERRUPTED);
        }
        let mut photos = self
            .scan
            .file_stamps()
            .filter(|(path, _)| file_intent(path) == OpenIntent::Image)
            .filter_map(|(path, stamp)| Some((path.file_name()?.to_owned(), stamp)))
            .collect::<HashMap<_, _>>();
        let (batch, keys) = self.publish(client).await?;
        // Directory::into_batch already checked the exact paths. Slot zero
        // is the directory marker, even when it has an image-like name.
        let stamps = batch
            .items()
            .iter()
            .enumerate()
            .skip(1)
            .filter_map(|(slot, item)| Some((slot, photos.remove(item.path()?.file_name()?)?)))
            .collect();
        if !photos.is_empty() {
            return Err(CHANGED);
        }
        Ok(GalleryBatch {
            batch,
            keys,
            stamps,
        })
    }

    /// Run in the background after rechecking the window, profile session
    /// and input gesture. Sorting does not occupy the profile writer.
    pub(crate) async fn publish(
        self,
        client: &ProfileClient,
    ) -> Result<(LocalBatch, Vec<Option<MediaKey>>), &'static str> {
        let Self {
            mut index,
            scan,
            directory,
            cancel,
        } = self;
        if cancel.is_cancelled() {
            return Err(INTERRUPTED);
        }
        let commit = cancel.clone();
        let pending = client
            .submit(move |db| {
                index
                    .publish_cancellable(db, vec![scan], &commit)
                    .map(|()| index)
                    .map_err(|_| CHANGED)
            })
            .map_err(|_| BUSY)?;
        let committed = pending.recv().await.map_err(|_| BUSY)??;
        if cancel.is_cancelled() {
            return Err(INTERRUPTED);
        }
        let path = directory.path().to_owned();
        let mut keys = vec![None];
        let order = committed.local_files(&path).map(|(key, path)| {
            keys.push(Some(key));
            path
        });
        let batch = directory.into_batch(order).ok_or(CHANGED)?;
        Ok((batch, keys))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_request_can_never_receive_an_old_batch() {
        let first = Request::default();
        let token = first.token();
        assert!(first.owns(&token));
        let second = Request::default();
        assert!(!second.owns(&token));
        drop(first);
        assert!(token.is_cancelled());
        assert!(second.owns(&second.token()));
    }

    #[test]
    fn registry_keys_follow_the_correct_authorized_rows_across_rescans() {
        use crate::profile::ProfileWorker;
        use futures::executor::block_on;
        use iris_data::ProfileMode;
        use std::fs;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let folder = root.join("chosen");
        fs::create_dir(&folder).unwrap();
        let clip = folder.join("frame2.mp4");
        let image = folder.join("frame10.png");
        fs::write(&image, b"still").unwrap();
        fs::write(&clip, b"takeA").unwrap();
        block_on(async {
            let worker = ProfileWorker::start(root, ProfileMode::Normal)
                .await
                .unwrap();
            let client = worker.client();
            let selected = Request::default();
            let scan = prepare(&client, folder.clone(), selected.token())
                .await
                .unwrap();
            drop(selected);
            assert!(scan.publish(&client).await.is_err());
            assert_eq!(
                resolve(&client, clip.clone(), CancelToken::new())
                    .await
                    .unwrap(),
                None
            );
            let fresh = prepare(&client, folder.clone(), CancelToken::new())
                .await
                .unwrap();
            let GalleryBatch {
                batch,
                keys,
                stamps,
            } = fresh.publish_gallery(&client).await.unwrap();
            assert_eq!(stamps.len(), 1);
            assert_eq!(stamps.get(&2).copied(), FileStamp::read(&image).unwrap());
            assert_eq!(batch.items()[1].path(), Some(clip.as_path()));
            assert_eq!(batch.items()[2].path(), Some(image.as_path()));
            assert_eq!(keys.len(), 3);
            assert!(keys[0].is_none() && keys[1].is_some() && keys[2].is_some());
            assert_ne!(keys[1], keys[2]);
            assert_eq!(
                resolve(&client, clip.clone(), CancelToken::new())
                    .await
                    .unwrap(),
                keys[1]
            );
            let moved = folder.join("frame11.mp4");
            fs::rename(&clip, &moved).unwrap();
            fs::write(&clip, b"takeB").unwrap();
            assert_eq!(
                resolve(&client, clip, CancelToken::new()).await.unwrap(),
                None
            );
            let refreshed = prepare(&client, folder, CancelToken::new()).await.unwrap();
            let GalleryBatch {
                keys: next,
                stamps: rescanned,
                ..
            } = refreshed.publish_gallery(&client).await.unwrap();
            assert_eq!(rescanned, stamps);
            assert_ne!(next[1], keys[1]);
            assert_eq!(next[2], keys[2]);
            assert_eq!(next[3], keys[1]);
            worker.shutdown().unwrap();
        });
    }
}
