//! A scan binds each photo to its original file. An ordinary local selection
//! can be retried after the user fixes a file at the selected path.
use super::{FileStamp, Loaded, thumbnail};
use iris_base::rt::CancelToken;
use std::{collections::HashMap, path::Path};

pub(super) enum Grant {
    Local,
    Indexed(FileStamp),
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

    pub(super) fn load(self, path: &Path, known: Option<FileStamp>, stop: &CancelToken) -> Loaded {
        match self {
            Self::Local => thumbnail::load(path, known, stop),
            Self::Indexed(stamp) => thumbnail::load_indexed(path, stamp, known, stop),
        }
    }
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
        assert!(mount.stage(rows.strip_range(96.)));
        assert_eq!(rows.navigate("end", 96.), Some(397));
        assert!(!mount.stage(rows.strip_range(96.)));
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
            .load(visible, None, &job.stop)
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
        };
        let indexed = || Grant::for_slot(Some(&stamps), row.slot).unwrap();
        let mut queue = Queue::<Error>::default();
        let mut cache = Cache::default();
        queue.show([(397, row)].into_iter());
        let first = queue.claim().unwrap();
        let tile = indexed().load(&path, None, &first.stop).unwrap().unwrap();
        assert_eq!(tile.revision, scanned);
        assert!(queue.finish(&first, || {
            assert!(cache.replace(row.id, Some(tile.revision)).is_none());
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
        let stale = indexed().load(&path, known, &reload.stop);
        assert!(matches!(stale, Err(Error::Open)));
        assert!(queue.finish(&reload, || {
            assert_eq!(cache.replace(row.id, None), known);
            stale.map(|_| ())
        }));
        assert_eq!(queue.failure(row.id), Some(&Error::Open));
        assert!(queue.retry(row, &Error::Open));
        let retry = queue.claim().unwrap();
        assert!(matches!(
            indexed().load(&path, None, &retry.stop),
            Err(Error::Open)
        ));
        let local = Grant::for_slot(None, row.slot).unwrap();
        let fresh = local.load(&path, known, &retry.stop).unwrap().unwrap();
        assert_ne!(fresh.revision, scanned);
        // A cache hit for the replacement also cannot bypass the scan.
        assert!(matches!(
            indexed().load(&path, Some(fresh.revision), &retry.stop),
            Err(Error::Open)
        ));
        let rescanned = HashMap::from([(row.slot, fresh.revision)]);
        let current = Grant::for_slot(Some(&rescanned), row.slot).unwrap();
        assert!(
            current
                .load(&path, Some(fresh.revision), &retry.stop)
                .unwrap()
                .is_none()
        );
        queue.cancel();
        assert!(!queue.finish(&retry, || panic!("retired scan published a tile")));
    }
}
