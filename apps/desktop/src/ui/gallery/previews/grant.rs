//! A scan binds each photo to its original file. An ordinary local selection
//! can be retried after the user fixes a file at the selected path. An
//! authorized remote item uses a bounded, revocable `ReadHandle` with zero
//! disk staging or offscreen prefetching.
use super::{FileStamp, thumbnail};
use iris_app::resources::{MAX_READ_BYTES, ReadHandle, ReadPurpose};
use iris_base::rt::CancelToken;
use iris_media::Error;
use std::{collections::HashMap, path::Path};

/// Hard cap on a single remote thumbnail fetch (4 MiB). Prevents a remote
/// source from exhausting memory or bandwidth during gallery browsing.
use crate::ui::sources::MAX_REMOTE_THUMBNAIL_BYTES;

pub(super) struct TilePixels {
    pub revision: Option<FileStamp>,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

pub(super) type Loaded = Result<Option<TilePixels>, Error>;

pub(super) enum Grant {
    Local,
    Indexed(FileStamp),
    Remote(ReadHandle),
}

impl Grant {
    pub(super) fn for_slot(
        stamps: Option<&HashMap<usize, FileStamp>>,
        slot: usize,
    ) -> Option<Self> {
        match stamps {
            Some(stamps) => stamps.get(&slot).copied().map(Self::Indexed),
            None => Some(Self::Local),
        }
    }

    pub(super) fn load(
        self,
        path: &Path,
        video: bool,
        known: Option<FileStamp>,
        stop: &CancelToken,
    ) -> Loaded {
        let map = |tile: thumbnail::Thumbnail| TilePixels {
            revision: Some(tile.revision),
            width: tile.width,
            height: tile.height,
            bgra: tile.bgra,
        };
        match self {
            Self::Local if video => {
                iris_media::poster(path, None, known, stop).map(|opt| opt.map(map))
            }
            Self::Indexed(stamp) if video => {
                iris_media::poster(path, Some(stamp), known, stop).map(|opt| opt.map(map))
            }
            Self::Local => thumbnail::load(path, known, stop).map(|opt| opt.map(map)),
            Self::Indexed(stamp) => {
                thumbnail::load_indexed(path, stamp, known, stop).map(|opt| opt.map(map))
            }
            Self::Remote(handle) => load_remote(handle, stop).map(Some),
        }
    }
}

/// Bounded, viewport-only remote thumbnail decode using an already-authorized
/// `ReadHandle`. Links cancellation to `stop`, enforces `ReadPurpose::Open`
/// and `MAX_REMOTE_THUMBNAIL_BYTES`, and rechecks authority after decode.
pub(super) fn load_remote(handle: ReadHandle, stop: &CancelToken) -> Result<TilePixels, Error> {
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    if handle.check().is_err() {
        return Err(Error::Open);
    }
    handle.cancel_with(stop).map_err(|_| Error::Closed)?;
    let size = handle.size();
    if handle.purpose() != ReadPurpose::Open || handle.range() != (0..size) || size == 0 {
        return Err(Error::Open);
    }
    if size > MAX_REMOTE_THUMBNAIL_BYTES {
        return Err(Error::ImageLimit);
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size as usize)
        .map_err(|_| Error::ImageLimit)?;
    let mut offset = 0u64;
    while offset < size {
        if stop.is_cancelled() {
            handle.revoke();
            return Err(Error::Closed);
        }
        if handle.check().is_err() {
            return Err(Error::Open);
        }
        let chunk_len = ((size - offset) as usize).min(MAX_READ_BYTES);
        let chunk = handle.read_at(offset, chunk_len).map_err(|_| Error::Open)?;
        bytes.extend_from_slice(&chunk);
        offset += chunk.len() as u64;
    }
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    if handle.check().is_err() {
        return Err(Error::Open);
    }
    let (width, height, bgra) = thumbnail::decode_bytes(&bytes, stop)?;
    drop(bytes);
    if stop.is_cancelled() {
        return Err(Error::Closed);
    }
    if handle.check().is_err() {
        return Err(Error::Open);
    }
    Ok(TilePixels {
        revision: None,
        width,
        height,
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::super::{Cache, Error, Queue, Row};
    use super::*;
    use std::fs;

    const DNG: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/preview/right.dng"
    ));

    fn sample_png() -> Vec<u8> {
        let mut out = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut out);
        image::ImageEncoder::write_image(
            encoder,
            &[220, 40, 20, 255].repeat(320 * 160),
            320,
            160,
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
        out
    }

    #[test]
    fn direct_and_listed_dng_follow_the_final_layout_of_a_long_filmstrip() {
        use super::super::{
            local,
            state::{Mount, Rows},
        };
        use iris_app::{LocalBatch, LocalInput};

        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/preview")
            .canonicalize()
            .unwrap();
        let path = folder.join("right.dng");
        let direct = LocalBatch::route([LocalInput::File(path.clone())]);
        assert_eq!(direct.playback(), Some(path.as_path()));
        let mut id = 0;
        assert!(local::index(&direct, &mut id).rows[0].photo);

        // These offscreen names have no files. Only the last visible slot
        // should reach the real thumbnail decoder.
        let marker = LocalInput::Directory {
            path: folder.clone(),
            truncated: false,
        };
        let offscreen = (0..397).map(|i| LocalInput::Listed(folder.join(format!("other{i}.jpg"))));
        let batch = LocalBatch::route(
            std::iter::once(marker)
                .chain(offscreen)
                .chain([LocalInput::Listed(path)]),
        );
        let mut rows = Rows::default();
        rows.replace(local::index(&batch, &mut id).rows, None, false, 0.)
            .unwrap();
        assert_eq!(rows.len(), 398);
        let mount = Mount::default();
        assert!(mount.stage(rows.strip_range(120.)));
        assert_eq!(rows.navigate("end", 120.), Some(397));
        assert!(!mount.stage(rows.strip_range(120.)));
        let range = mount.layout();
        assert_eq!(range, 397..398);
        let mut queue = Queue::<Error>::default();
        queue.show(range.filter_map(|i| rows.at(i).map(|row| (i, row))));
        let job = queue.claim().unwrap();
        assert_eq!(job.row.slot, 398);
        assert!(queue.claim().is_none());
        let visible = batch.items()[job.row.slot].path().unwrap();
        let tile = Grant::for_slot(None, job.row.slot)
            .unwrap()
            .load(visible, false, None, &job.stop)
            .unwrap()
            .unwrap();
        assert_eq!((tile.width, tile.height), (107, 160));
        assert_eq!(batch.playback(), None);
    }

    #[test]
    fn indexed_last_row_keeps_its_scanned_object_when_scrolled_out_and_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("last.DNG");
        fs::write(&path, DNG).unwrap();
        let scanned = FileStamp::read(&path).unwrap().unwrap();
        let stamps = HashMap::from([(398, scanned)]);
        // Slot zero belongs to the directory. A filtered index isn't a slot.
        assert!(Grant::for_slot(Some(&stamps), 397).is_none());
        let row = Row {
            id: 42,
            slot: 398,
            photo: true,
            video: false,
        };
        let indexed = || Grant::for_slot(Some(&stamps), row.slot).unwrap();
        let mut queue = Queue::<Error>::default();
        let mut cache = Cache::default();
        queue.show([(397, row)].into_iter());
        let first = queue.claim().unwrap();
        let tile = indexed()
            .load(&path, false, None, &first.stop)
            .unwrap()
            .unwrap();
        assert_eq!(tile.revision, Some(scanned));
        assert!(queue.finish(&first, || {
            assert!(cache.replace(row.id, tile.revision).is_none());
            Ok(())
        }));
        assert!(queue.verified(row.id));
        queue.show(std::iter::empty());
        assert!(!queue.verified(row.id));
        fs::rename(&path, path.with_extension("old")).unwrap();
        fs::write(&path, DNG).unwrap();
        queue.show([(397, row)].into_iter());
        let reload = queue.claim().unwrap();
        let known = cache.get(row.id).copied();
        assert_eq!(known, Some(scanned));
        let stale = indexed().load(&path, false, known, &reload.stop);
        assert!(matches!(stale, Err(Error::Open)));
        assert!(queue.finish(&reload, || {
            assert_eq!(cache.replace(row.id, None), known);
            stale.map(|_| ())
        }));
        assert_eq!(queue.failure(row.id), Some(&Error::Open));
        assert!(queue.retry(row, &Error::Open));
        let retry = queue.claim().unwrap();
        assert!(matches!(
            indexed().load(&path, false, None, &retry.stop),
            Err(Error::Open)
        ));
        let local = Grant::for_slot(None, row.slot).unwrap();
        let fresh = local
            .load(&path, false, known, &retry.stop)
            .unwrap()
            .unwrap();
        assert_ne!(fresh.revision, Some(scanned));
        // A cache hit for the replacement also cannot bypass the scan.
        assert!(matches!(
            indexed().load(&path, false, fresh.revision, &retry.stop),
            Err(Error::Open)
        ));
        let rescanned = HashMap::from([(row.slot, fresh.revision.unwrap())]);
        let current = Grant::for_slot(Some(&rescanned), row.slot).unwrap();
        assert!(
            current
                .load(&path, false, fresh.revision, &retry.stop)
                .unwrap()
                .is_none()
        );
        queue.cancel();
        assert!(!queue.finish(&retry, || panic!("retired scan published a tile")));
    }

    #[test]
    fn mixed_398_item_gallery_fetches_remote_thumbnails_only_for_visible_viewport_and_stops_on_revocation()
     {
        use iris_app::resources::{ReadSource, ResourceId};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let png_bytes: Arc<[u8]> = sample_png().into();
        let expires = Instant::now() + Duration::from_secs(30);
        let make_source = |object: u64, bytes: Arc<[u8]>| {
            ReadSource::from_bytes(
                ResourceId {
                    profile: 1,
                    account: 2,
                    source: 3,
                    object,
                    revision: 1,
                    representation: 0,
                },
                bytes,
            )
            .no_store()
        };

        // 398-item mixed gallery (even rows photos, odd rows videos).
        // Only the 4 visible rows (390..398 -> 4 photo slots) are shown;
        // at most PARALLEL (= 3) concurrent jobs can be claimed at once.
        let mut queue = Queue::<Error>::default();
        let mut cache = Cache::<(u32, u32)>::default();
        let visible_rows = (390..398).map(|slot| {
            (
                slot,
                Row {
                    id: slot as u64 + 1,
                    slot,
                    photo: slot % 2 == 0,
                    video: false,
                },
            )
        });
        queue.show(visible_rows);
        assert_eq!(queue.pending_count(), 4);
        let job_a = queue.claim().unwrap();
        let job_b = queue.claim().unwrap();
        let job_c = queue.claim().unwrap();
        assert!(queue.claim().is_none(), "must honor PARALLEL = 3 cap");
        assert_eq!((queue.active_count(), queue.pending_count()), (3, 1));

        let src_a = make_source(390, Arc::clone(&png_bytes));
        let handle_a = src_a
            .grant(ReadPurpose::Open, 0..src_a.size(), expires)
            .unwrap();
        let tile = Grant::Remote(handle_a)
            .load(Path::new("/unused"), false, None, &job_a.stop)
            .unwrap()
            .unwrap();
        assert_eq!((tile.width, tile.height), (160, 80));
        assert!(tile.revision.is_none());
        assert!(queue.finish(&job_a, || {
            cache.replace(job_a.row.id, Some((tile.width, tile.height)));
            Ok(())
        }));
        assert!(queue.verified(job_a.row.id));

        // Revoking source B stops remote thumbnail loading immediately.
        let src_b = make_source(392, Arc::clone(&png_bytes));
        let handle_b = src_b
            .grant(ReadPurpose::Open, 0..src_b.size(), expires)
            .unwrap();
        src_b.revoke_all();
        assert!(matches!(
            Grant::Remote(handle_b).load(Path::new("/unused"), false, None, &job_b.stop),
            Err(Error::Open)
        ));

        // Wrong purpose or oversized remote payload (> MAX_REMOTE_THUMBNAIL_BYTES) fails closed.
        let download_handle = src_a
            .grant(ReadPurpose::Download, 0..src_a.size(), expires)
            .unwrap();
        assert!(matches!(
            load_remote(download_handle, &job_c.stop),
            Err(Error::Open)
        ));
        let huge_src = make_source(
            999,
            vec![0u8; MAX_REMOTE_THUMBNAIL_BYTES as usize + 1].into(),
        );
        let huge_handle = huge_src
            .grant(ReadPurpose::Open, 0..huge_src.size(), expires)
            .unwrap();
        assert!(matches!(
            load_remote(huge_handle, &job_c.stop),
            Err(Error::ImageLimit)
        ));

        // Scrolling away cancels in-flight remote jobs so stale tiles never publish.
        queue.show(std::iter::empty());
        assert!(job_b.stop.is_cancelled() && job_c.stop.is_cancelled());
        assert!(!queue.finish(&job_c, || panic!("scrolled-out remote tile published")));
    }

    #[test]
    fn disconnecting_remote_album_aborts_in_flight_thumbnail_get_and_blocks_follow_up_reads() {
        use std::{
            io::{BufRead, BufReader, ErrorKind},
            time::{Duration, Instant},
        };

        let (server, album) = crate::ui::sources::loopback_album(&[
            ("photo-00.png", 1024, "\"v1\""),
            ("photo-01.png", 1024, "\"v1\""),
        ]);
        let in_flight = album.grant(0).unwrap();
        let retained = album.grant(1).unwrap();
        let stop = CancelToken::new();
        let mut live = Some(album);

        let result = std::thread::scope(|scope| {
            let worker = scope.spawn(|| load_remote(in_flight, &stop));
            let deadline = Instant::now() + Duration::from_secs(5);
            let socket = loop {
                match server.accept() {
                    Ok((socket, _)) => break socket,
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        assert!(!worker.is_finished() && Instant::now() < deadline);
                        std::thread::park_timeout(Duration::from_millis(1));
                    }
                    Err(err) => panic!("loopback accept failed: {err}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut headers).unwrap() > 0);
            }
            assert!(headers.starts_with("GET /dav/photo-00.png HTTP/1.1\r\n"));
            assert!(headers.contains("\r\nRange: bytes=0-1023\r\n"));

            // Disconnect the gallery album while the GET is still open and stalled.
            drop(live.take());
            let started = Instant::now();
            while !worker.is_finished() {
                assert!(
                    started.elapsed() < Duration::from_secs(2),
                    "in-flight thumbnail GET did not cancel on album disconnect"
                );
                std::thread::park_timeout(Duration::from_millis(1));
            }
            drop(reader);
            drop(socket);
            worker.join().unwrap()
        });
        assert!(matches!(result, Err(Error::Open)));
        // Retained thumbnail handle from the disconnected album must fail
        // immediately without contacting the server again.
        assert!(matches!(load_remote(retained, &stop), Err(Error::Open)));
        assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }
}
