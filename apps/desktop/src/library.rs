//! Local grants remain with the window. Hashing runs on a background executor,
//! outside the profile writer, and only confirmed entries reach the gallery.
mod directory;
pub(crate) mod lists;
pub(crate) mod relink;

use crate::{profile::ProfileClient, startup};
use directory::Directory;
use iris_app::{
    LocalBatch, OpenIntent, file_intent,
    resume::{MediaKey, ProfileId},
};
use iris_base::{fs_util::FileStamp, rt::CancelToken};
use iris_data::library::{IndexError, LibraryIndex, LibraryRevision, Scan, VerifiedFile};
use std::{collections::HashMap, io::ErrorKind, path::PathBuf};

/// Resolve the label in the receiving window. A scan can outlive a language
/// change, and the worker must never include a path in a status message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReadError {
    Busy,
    Changed,
    Interrupted,
    Folder,
    Limit,
    Incomplete,
}

impl ReadError {
    pub(crate) fn message(self, english: bool) -> &'static str {
        if english {
            match self {
                Self::Busy => "Library unavailable. Try again later.",
                Self::Changed => "File or library changed. Select it again.",
                Self::Interrupted => "Reading cancelled.",
                Self::Folder => "Choose a readable local folder.",
                Self::Limit => "Too many items. Choose a folder with up to 65,535 items.",
                Self::Incomplete => "Could not read the entire folder. Check the files and retry.",
            }
        } else {
            match self {
                Self::Busy => "资料库暂不可用，请稍后重试",
                Self::Changed => "文件或资料库已更改，请重新选择",
                Self::Interrupted => "已取消读取",
                Self::Folder => "请重新选择可读取的本地文件夹",
                Self::Limit => "目录项目过多，单次最多检查 65,535 项",
                Self::Incomplete => "未能完整读取目录，请检查文件后重试",
            }
        }
    }
}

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

async fn snapshot(client: &ProfileClient, cancel: &CancelToken) -> Result<LibraryIndex, ReadError> {
    let token = cancel.clone();
    client
        .submit(move |db| {
            if token.is_cancelled() {
                return Err(ReadError::Interrupted);
            }
            LibraryIndex::open(db).map_err(|_| ReadError::Busy)
        })
        .map_err(|_| ReadError::Busy)?
        .recv()
        .await
        .map_err(|_| ReadError::Busy)?
}

/// Run on a background executor. Do not discover or grant sibling paths when
/// the user has opened only one file. Recheck the load on receipt of a key.
pub(crate) async fn resolve(
    client: &ProfileClient,
    path: PathBuf,
    cancel: CancelToken,
) -> Result<Option<MediaKey>, &'static str> {
    Ok(resolve_entry(client, path, cancel)
        .await
        .map_err(|error| error.message(false))?
        .map(|(_, key)| key))
}

/// Progress for a file the user opened directly. Reads metadata only: hashing
/// a whole film just to remember its position would hold up playback.
pub(crate) fn loose(
    client: &ProfileClient,
    path: &std::path::Path,
) -> Option<(MediaKey, FileStamp)> {
    let stamp = FileStamp::follow(path).ok()?;
    let media = MediaKey::loose(
        ProfileId(client.profile_id()),
        path.to_str()?,
        stamp.revision_key(),
    );
    Some((media, stamp))
}

pub(crate) fn matches_file(path: &std::path::Path, stamp: FileStamp) -> bool {
    startup::recheck_media(path) && FileStamp::verify(path, Some(&stamp)).is_ok()
}

/// Capture the file stamp of an authorized local media file at open time.
pub(crate) fn open_stamp(path: &std::path::Path) -> Option<FileStamp> {
    if !path.is_absolute() || !startup::recheck_media(path) {
        return None;
    }
    FileStamp::read(path).ok().flatten()
}

/// A recent item or a time link grants one specific file. Do not run
/// directory expansion if its path is later occupied by a directory.
pub(crate) fn verified_batch(path: PathBuf, stamp: FileStamp) -> Option<LocalBatch> {
    matches_file(&path, stamp).then(|| LocalBatch::route([iris_app::LocalInput::File(path)]))
}

/// Add the one file the user opened, because something of theirs now points at
/// it. Run on a background executor: the whole file is read only if it still
/// matches the `FileStamp` captured when playback opened.
pub(crate) async fn add(
    client: &ProfileClient,
    path: PathBuf,
    expected: FileStamp,
    cancel: CancelToken,
) -> Result<MediaKey, ReadError> {
    if !path.is_absolute() || !matches_file(&path, expected) {
        return Err(ReadError::Changed);
    }
    let file =
        VerifiedFile::read_stamped(path, expected, &cancel).map_err(|error| match error {
            IndexError::File(ErrorKind::Interrupted) => ReadError::Interrupted,
            _ => ReadError::Changed,
        })?;
    client
        .submit(move |db| {
            let mut index = LibraryIndex::open(db).map_err(|_| ReadError::Busy)?;
            index.add(db, file, &cancel).map_err(|_| ReadError::Changed)
        })
        .map_err(|_| ReadError::Busy)?
        .recv()
        .await
        .map_err(|_| ReadError::Busy)?
}

pub(crate) async fn resolve_entry(
    client: &ProfileClient,
    path: PathBuf,
    cancel: CancelToken,
) -> Result<Option<(LibraryIndex, MediaKey)>, ReadError> {
    Ok(resolve_file(client, path, cancel)
        .await?
        .map(|(index, key, _)| (index, key)))
}

/// Keep the matched file version across asynchronous desktop callbacks.
pub(crate) async fn resolve_file(
    client: &ProfileClient,
    path: PathBuf,
    cancel: CancelToken,
) -> Result<Option<(LibraryIndex, MediaKey, FileStamp)>, ReadError> {
    let (index, media) = lookup(client, path, cancel).await?;
    Ok(media.map(|(key, stamp)| (index, key, stamp)))
}

#[derive(Clone, Copy)]
pub(crate) struct Position {
    pub media: MediaKey,
    pub stamp: Option<FileStamp>,
    pub standalone: Option<LibraryRevision>,
}

/// Keep a negative lookup tied to its index revision until the progress
/// writer has registered the opened standalone file.
pub(crate) async fn resolve_position(
    client: &ProfileClient,
    path: PathBuf,
    cancel: CancelToken,
) -> Result<Option<Position>, ReadError> {
    let (index, verified) = lookup(client, path.clone(), cancel).await?;
    Ok(match verified {
        Some((media, stamp)) => Some(Position {
            media,
            stamp: Some(stamp),
            standalone: None,
        }),
        None => loose(client, &path).map(|(media, stamp)| Position {
            media,
            stamp: Some(stamp),
            standalone: Some(index.revision()),
        }),
    })
}

async fn lookup(
    client: &ProfileClient,
    path: PathBuf,
    cancel: CancelToken,
) -> Result<(LibraryIndex, Option<(MediaKey, FileStamp)>), ReadError> {
    if cancel.is_cancelled() {
        return Err(ReadError::Interrupted);
    }
    if !path.is_absolute() || !startup::recheck_media(&path) {
        return Err(ReadError::Changed);
    }
    let index = snapshot(client, &cancel).await?;
    let Some(found) = index
        .resolve_local(&path, &cancel)
        .map_err(|_| ReadError::Changed)?
    else {
        return Ok((index, None));
    };
    let stamp = found.stamp();
    let token = cancel.clone();
    let key = client
        .submit(move |db| {
            if token.is_cancelled() {
                return Err(ReadError::Interrupted);
            }
            found.confirm(db).map_err(|_| ReadError::Changed)
        })
        .map_err(|_| ReadError::Busy)?
        .recv()
        .await
        .map_err(|_| ReadError::Busy)??;
    if cancel.is_cancelled() {
        return Err(ReadError::Interrupted);
    }
    Ok((index, Some((key, stamp))))
}

/// Run on a background executor with exactly one directory picker response.
pub(crate) async fn prepare(
    client: &ProfileClient,
    selected: PathBuf,
    cancel: CancelToken,
) -> Result<Prepared, ReadError> {
    let index = snapshot(client, &cancel).await?;
    if cancel.is_cancelled() {
        return Err(ReadError::Interrupted);
    }
    let mut directory = Directory::selected(&selected).map_err(|_| ReadError::Folder)?;
    let path = directory.path().to_owned();
    let scan = index
        .revision()
        .scan_cancellable(&path, directory.files(&cancel), &cancel)
        .map_err(|error| match error {
            IndexError::File(ErrorKind::Interrupted) => ReadError::Interrupted,
            IndexError::File(ErrorKind::FileTooLarge) => ReadError::Limit,
            _ => ReadError::Incomplete,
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
    ) -> Result<GalleryBatch, ReadError> {
        if self.cancel.is_cancelled() {
            return Err(ReadError::Interrupted);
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
            return Err(ReadError::Changed);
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
    ) -> Result<(LocalBatch, Vec<Option<MediaKey>>), ReadError> {
        let Self {
            mut index,
            scan,
            directory,
            cancel,
        } = self;
        if cancel.is_cancelled() {
            return Err(ReadError::Interrupted);
        }
        let commit = cancel.clone();
        let pending = client
            .submit(move |db| {
                index
                    .publish_cancellable(db, vec![scan], &commit)
                    .map(|()| index)
                    .map_err(|_| ReadError::Changed)
            })
            .map_err(|_| ReadError::Busy)?;
        let committed = pending.recv().await.map_err(|_| ReadError::Busy)??;
        if cancel.is_cancelled() {
            return Err(ReadError::Interrupted);
        }
        let path = directory.path().to_owned();
        let mut keys = Vec::with_capacity(committed.view().len() + 1);
        keys.push(None);
        let order = committed.local_files(&path).map(|(key, path)| {
            keys.push(Some(key));
            path
        });
        let batch = directory.into_batch(order).ok_or(ReadError::Changed)?;
        Ok((batch, keys))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::resume::progress_key;
    use iris_data::db::{Change, Collection};

    #[test]
    fn a_recent_file_replaced_by_a_directory_does_not_expand_into_its_contents() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap().join("film.mp4");
        std::fs::write(&path, b"first cut").unwrap();
        let stamp = FileStamp::follow(&path).unwrap();
        let granted = verified_batch(path.clone(), stamp).unwrap();
        assert_eq!(granted.items().len(), 1);
        assert_eq!(granted.start_row(), Some(0));
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("not-selected.mp4"), b"another cut").unwrap();
        assert!(verified_batch(path, stamp).is_none());
    }

    #[test]
    fn folder_errors_follow_the_receiving_language_without_file_details() {
        for (error, zh, en) in [
            (ReadError::Busy, "资料库暂不可用", "Library unavailable"),
            (ReadError::Changed, "已更改", "library changed"),
            (ReadError::Interrupted, "已取消读取", "cancelled"),
            (ReadError::Folder, "本地文件夹", "local folder"),
            (ReadError::Limit, "65,535", "65,535"),
            (ReadError::Incomplete, "完整读取目录", "entire folder"),
        ] {
            assert!(error.message(false).contains(zh));
            assert!(error.message(true).contains(en));
            assert!(error.message(true).is_ascii());
            assert!(!error.message(true).contains(['/', '\\']));
        }
    }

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
    fn an_opened_file_joins_alone_and_keeps_its_position() {
        use crate::profile::ProfileWorker;
        use futures::executor::block_on;
        use iris_data::ProfileMode;
        use std::fs;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let clip = root.join("clip.mp4");
        fs::write(&clip, b"take").unwrap();
        fs::write(root.join("neighbor.mp4"), b"other").unwrap();
        block_on(async {
            let worker = ProfileWorker::start(root, ProfileMode::Normal)
                .await
                .unwrap();
            let client = worker.client();
            let (before, open) = loose(&client, &clip).unwrap();
            let store = |key: MediaKey, seconds: u8| {
                let mut bytes = [0_u8; 153];
                bytes[0] = 1;
                bytes[1] = seconds;
                bytes[13] = 120;
                let key = progress_key(key);
                client
                    .submit(move |db| {
                        let expected = db
                            .get(Collection::Progress, &key)?
                            .map(|record| record.revision);
                        let change = Change {
                            collection: Collection::Progress,
                            key: &key,
                            expected,
                            value: &bytes,
                        };
                        db.commit(db.session_id(), &[change])
                    })
                    .unwrap()
            };
            store(before, 12).recv().await.unwrap().unwrap();
            let key = add(&client, clip.clone(), open, CancelToken::new())
                .await
                .unwrap();
            assert!(!key.is_loose());
            assert_eq!(
                resolve(&client, clip.clone(), CancelToken::new()).await,
                Ok(Some(key))
            );
            let (_, matched, stamp) = resolve_file(&client, clip.clone(), CancelToken::new())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(matched, key);
            assert_eq!(stamp, FileStamp::follow(&clip).unwrap());
            let read = || {
                let name = progress_key(key);
                client
                    .submit(move |db| {
                        let entries = LibraryIndex::open(db).unwrap().view().entries().count();
                        let record = db.get(Collection::Progress, &name).unwrap().unwrap();
                        (entries, record.value)
                    })
                    .unwrap()
            };
            let (count, raw) = read().recv().await.unwrap();
            assert_eq!(count, 1);
            assert_eq!(
                iris_app::resume::saved(&raw).unwrap().position.as_secs(),
                12
            );
            store(before, 55).recv().await.unwrap().unwrap();
            assert_eq!(
                add(&client, clip.clone(), open, CancelToken::new())
                    .await
                    .unwrap(),
                key
            );
            assert_eq!(read().recv().await.unwrap(), (1, raw));
            worker.shutdown().unwrap();
        });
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
            assert_eq!(
                scan.publish(&client).await.err(),
                Some(ReadError::Interrupted)
            );
            let absent = folder.join("missing-directory");
            assert_eq!(
                prepare(&client, absent, CancelToken::new()).await.err(),
                Some(ReadError::Folder)
            );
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

    #[test]
    fn same_name_size_and_modified_time_cannot_link_a_replacement_to_the_old_cut() {
        use crate::profile::ProfileWorker;
        use futures::executor::block_on;
        use iris_data::ProfileMode;
        use std::fs::{self, File, FileTimes};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let clip = root.join("show.mp4");
        let other = root.join("other.mp4");
        fs::write(&clip, b"takeA").unwrap();
        fs::write(&other, b"takeB").unwrap();
        let stamp = fs::metadata(&clip).unwrap().modified().unwrap();
        File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_times(FileTimes::new().set_modified(stamp))
            .unwrap();
        block_on(async {
            let worker = ProfileWorker::start(root.clone(), ProfileMode::Normal)
                .await
                .unwrap();
            let client = worker.client();
            let (first, version) = loose(&client, &clip).unwrap();
            let saved = client
                .submit(move |db| {
                    db.commit(
                        db.session_id(),
                        &[Change {
                            collection: Collection::Progress,
                            key: &progress_key(first),
                            expected: None,
                            value: b"original record",
                        }],
                    )
                })
                .unwrap()
                .recv()
                .await
                .unwrap()
                .unwrap();
            worker.shutdown().unwrap();
            let worker = ProfileWorker::start(root.clone(), ProfileMode::Normal)
                .await
                .unwrap();
            let client = worker.client();
            assert_eq!(fs::read(&clip).unwrap(), b"takeA");
            assert_eq!(loose(&client, &clip), Some((first, version)));
            assert!(matches_file(&clip, version));
            fs::rename(&clip, root.join("original.mp4")).unwrap();
            fs::rename(&other, &clip).unwrap();
            assert_eq!(fs::metadata(&clip).unwrap().modified().unwrap(), stamp);
            let (replacement, fresh) = loose(&client, &clip).unwrap();
            assert!(!matches_file(&clip, version));
            assert!(matches_file(&clip, fresh));
            assert_eq!(replacement.content, first.content);
            assert_ne!(replacement.revision, first.revision);
            let read = client
                .submit(move |db| {
                    let get = |k| db.get(Collection::Progress, &progress_key(k)).unwrap();
                    (get(first).unwrap(), get(replacement))
                })
                .unwrap()
                .recv()
                .await
                .unwrap();
            assert_eq!(read.0.revision, saved);
            assert_eq!(read.0.value, b"original record");
            assert!(read.1.is_none());
            worker.shutdown().unwrap();
        });
    }

    #[test]
    fn replacing_unlisted_file_during_playback_blocks_library_enrollment() {
        use crate::profile::ProfileWorker;
        use futures::executor::block_on;
        use iris_data::ProfileMode;
        use std::fs::{self, File, FileTimes};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let clip = root.join("show.mp4");
        let other = root.join("other.mp4");
        fs::write(&clip, b"takeA").unwrap();
        fs::write(&other, b"takeB").unwrap();
        let mtime = fs::metadata(&clip).unwrap().modified().unwrap();
        File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_times(FileTimes::new().set_modified(mtime))
            .unwrap();
        block_on(async {
            let worker = ProfileWorker::start(root.clone(), ProfileMode::Normal)
                .await
                .unwrap();
            let client = worker.client();
            let (_loose_a, stamp_a) = loose(&client, &clip).unwrap();
            assert_eq!(open_stamp(&clip), Some(stamp_a));
            // Externally replace the unlisted file during playback with same size & mtime.
            fs::rename(&clip, root.join("original.mp4")).unwrap();
            fs::rename(&other, &clip).unwrap();
            assert_eq!(fs::metadata(&clip).unwrap().modified().unwrap(), mtime);
            // Counterexample: enrolling the playback session must NOT bind to replacement B.
            assert_eq!(
                add(&client, clip.clone(), stamp_a, CancelToken::new()).await,
                Err(ReadError::Changed)
            );
            // In-place overwrite must also be rejected for the captured open stamp.
            let stamp_b = open_stamp(&clip).unwrap();
            fs::write(&clip, b"takeC_modified_in_place").unwrap();
            assert_eq!(
                add(&client, clip.clone(), stamp_b, CancelToken::new()).await,
                Err(ReadError::Changed)
            );
            // Symlink swap at the same path must also be rejected.
            #[cfg(unix)]
            {
                let stamp_before_link = open_stamp(&clip).unwrap();
                let target = root.join("symlink_target.mp4");
                fs::write(&target, b"takeD").unwrap();
                fs::remove_file(&clip).unwrap();
                std::os::unix::fs::symlink(&target, &clip).unwrap();
                assert_eq!(
                    add(&client, clip.clone(), stamp_before_link, CancelToken::new()).await,
                    Err(ReadError::Changed)
                );
                fs::remove_file(&clip).unwrap();
                fs::write(&clip, b"takeE_restored_regular").unwrap();
            }
            let entries = client
                .submit(|db| LibraryIndex::open(db).unwrap().view().entries().count())
                .unwrap()
                .recv()
                .await
                .unwrap();
            assert_eq!(entries, 0);
            // Normal control: unchanged file with matching open-time stamp enrolls cleanly.
            let stamp_c = open_stamp(&clip).unwrap();
            let enrolled = add(&client, clip.clone(), stamp_c, CancelToken::new())
                .await
                .unwrap();
            assert!(!enrolled.is_loose());
            let entries = client
                .submit(|db| LibraryIndex::open(db).unwrap().view().entries().count())
                .unwrap()
                .recv()
                .await
                .unwrap();
            assert_eq!(entries, 1);
            worker.shutdown().unwrap();
        });
    }
}
