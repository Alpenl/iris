use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;

use crate::bounded_json;
use crate::profile_restore::StoreWriteLock;
use crate::{fs_util, media_uri::MediaUri};

use super::{
    AnnotationEdit, AnnotationError, AnnotationPage, AnnotationStore, Annotations, BYTE_LIMIT,
    Records, next_revision, read, validate,
};

/// Immutable, accounted database view. Replacing it on the UI thread does not
/// clone the database. A late background completion cannot replace a newer one.
#[derive(Clone)]
pub struct AnnotationSnapshot {
    pub(in crate::store) directory: PathBuf,
    revision: u64,
    records: Arc<Records>,
    lease: Option<Arc<dyn Any + Send + Sync>>,
}

#[derive(Clone)]
pub struct AnnotationTarget {
    directory: PathBuf,
}

impl AnnotationTarget {
    pub(in crate::store) fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    fn lock(&self) -> Result<StoreWriteLock, AnnotationError> {
        fs_util::lock_file(&self.directory.join("annotations.lock"))
            .map(StoreWriteLock)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::WouldBlock {
                    AnnotationError::Backpressure
                } else {
                    AnnotationError::Io
                }
            })
    }

    /// Background-only. The file lock serializes merge/commit and revision
    /// allocation; cancellation is checked immediately before atomic publication.
    /// After publication a cancellation does not undo the user's stored edit.
    pub fn transact(
        &self,
        mutation: Option<(&[MediaUri], &AnnotationEdit)>,
        owner: &str,
        reserve_bytes: impl Fn(&str, u64) -> Result<Arc<dyn Any + Send + Sync>, AnnotationError>,
        check: impl Fn() -> Result<(), AnnotationError>,
    ) -> Result<AnnotationSnapshot, AnnotationError> {
        let _scratch = reserve_bytes(owner, 64 << 20)?;
        check()?;
        std::fs::create_dir_all(&self.directory).map_err(|_| AnnotationError::Io)?;
        let _lock = self.lock()?;
        let path = self.directory.join("annotations.json");
        // Errors while reading the canonical file describe on-disk corruption
        // or an unreadable replacement. Keep those distinct from validation of
        // the caller's edit below so the application can enter its fail-closed
        // state when a transaction discovers damage after startup.
        let (mut records, original) = read(&path).map_err(|error| match error {
            AnnotationError::InvalidArgument | AnnotationError::QuotaExceeded => {
                AnnotationError::Io
            }
            other => other,
        })?;
        if let Some((uris, edit)) = mutation {
            if uris.is_empty() || uris.len() > 1000 {
                return Err(AnnotationError::InvalidArgument);
            }
            for uri in uris {
                if uri.is_archive() || !uri.may_share_identity() {
                    return Err(AnnotationError::Denied);
                }
                let key = uri.to_uri_string();
                if key.len() > 8192 {
                    return Err(AnnotationError::QuotaExceeded);
                }
                records.entry(key.clone()).or_default().edit(edit)?;
                if records[&key].empty() {
                    records.remove(&key);
                }
            }
        }
        validate(&records)?;
        // Store data survives uninstall; charge its retained memory to the host,
        // while parsing and mutation remain charged to the requesting owner.
        let retained = 4096
            + records
                .iter()
                .map(|(key, v)| {
                    key.capacity()
                        + 512
                        + v.markers
                            .iter()
                            .map(|(id, m)| {
                                id.capacity() + m.id.capacity() + m.label.capacity() + 256
                            })
                            .sum::<usize>()
                })
                .sum::<usize>();
        let lease = reserve_bytes("host.annotation-store", retained as u64)?;
        let revision = next_revision()?;
        if mutation.is_some() {
            let bytes = bounded_json::encode(&records, BYTE_LIMIT)?;
            check()?;
            crate::profile_restore::guard_store_write(&path).map_err(|_| AnnotationError::Io)?;
            fs_util::atomic_write_private_at(&path, &bytes, original.as_ref())
                .map_err(|_| AnnotationError::Io)?;
        } else {
            check()?;
        }
        Ok(AnnotationSnapshot {
            directory: self.directory.clone(),
            revision,
            records: Arc::new(records),
            lease: Some(lease),
        })
    }
}

impl AnnotationSnapshot {
    /// Share an accepted disk view with sibling windows without copying the
    /// records or losing the revision assigned under the writer lock. Only
    /// background transactions have a retained-memory lease.
    pub fn from_store(store: &crate::store::Store) -> Option<Self> {
        if !store.annotations_available() {
            return None;
        }
        Some(Self {
            directory: store.target_dir()?,
            revision: store.annotations.revision,
            records: Arc::clone(&store.annotations.records),
            lease: store.annotations.lease.clone(),
        })
    }

    pub fn page(
        &self,
        uris: &[MediaUri],
        index: u32,
        offset: u32,
    ) -> Result<AnnotationPage, AnnotationError> {
        let uri = uris
            .get(index as usize)
            .ok_or(AnnotationError::RangeInvalid)?;
        let empty = Annotations::default();
        let value = self.records.get(&uri.to_uri_string()).unwrap_or(&empty);
        if offset as usize > value.markers.len() {
            return Err(AnnotationError::RangeInvalid);
        }
        let markers: Vec<_> = value
            .markers
            .values()
            .skip(offset as usize)
            .take(32)
            .cloned()
            .collect();
        let next = offset + markers.len() as u32;
        Ok(AnnotationPage {
            index,
            rating: value.rating,
            color: value.color,
            markers,
            next_marker: ((next as usize) < value.markers.len()).then_some(next),
        })
    }
}

impl AnnotationStore {
    pub fn accept(&mut self, snapshot: AnnotationSnapshot) -> bool {
        if snapshot.revision <= self.revision {
            return false;
        }
        let changed = !self.loaded || self.is_write_blocked() || self.records != snapshot.records;
        self.records = snapshot.records;
        self.loaded = true;
        // Only a successful read or commit publishes a snapshot, so the
        // canonical file was readable at this revision.
        self.write_guard.clear();
        self.revision = snapshot.revision;
        self.lease = snapshot.lease;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::{AnnotationEdit, AnnotationError, AnnotationStore, AnnotationTarget, MediaUri};
    use crate::store::{ColorLabel, PhotoMarkChange, TimeMarker};
    use crate::test_util::TestDir;
    use std::any::Any;
    use std::cell::Cell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[cfg(unix)]
    #[test]
    fn refresh_sees_committed_rating_while_a_duplicate_lock_descriptor_survives() {
        let dir = TestDir::new("annotation-lock-duplicate");
        let target = AnnotationTarget::new(dir.path().to_owned());
        let writer = target.lock().unwrap();
        // Hold the same open file description across transaction end, as a
        // concurrent child launch can do until it processes close-on-exec.
        let inherited = writer.0.try_clone().unwrap();
        std::fs::write(
            dir.join("annotations.json"),
            br#"{"https://example.org/video":{"rating":4}}"#,
        )
        .unwrap();
        assert!(!AnnotationStore::load(dir.path()).loaded);
        drop(writer);

        let store = AnnotationStore::load(dir.path());
        let uri = MediaUri::parse("https://example.org/video");
        assert_eq!(store.get(&uri).map(|value| value.rating), Some(4));
        drop(inherited);
    }

    #[test]
    fn guarded_photo_edits_preserve_other_fields_and_reject_stale_undo() {
        let dir = TestDir::new("photo-compare");
        let target = AnnotationTarget::new(dir.path().to_path_buf());
        let uri = [MediaUri::Local(dir.path().join("photo.jpg"))];
        let apply = |edit: AnnotationEdit| {
            target.transact(
                Some((&uri, &edit)),
                "host",
                |_, _| Ok(Arc::new(())),
                || Ok(()),
            )
        };
        let rating = PhotoMarkChange::Rating {
            before: 0,
            after: 3,
        };
        let color = PhotoMarkChange::Color {
            before: None,
            after: Some(ColorLabel::Green),
        };
        apply(AnnotationEdit::Photo(rating)).unwrap();
        let marker = TimeMarker {
            id: "other".into(),
            position_ms: 0,
            label: "kept".into(),
            color: None,
        };
        apply(AnnotationEdit::UpsertMarker {
            marker: marker.clone(),
        })
        .unwrap();
        let legacy = apply(AnnotationEdit::Photo(color)).unwrap();
        let path = dir.path().join("annotations.json");
        let before = std::fs::read_to_string(&path).unwrap();
        let rejection = PhotoMarkChange::Rejected {
            before: false,
            after: true,
        };
        let rejected = apply(AnnotationEdit::Photo(rejection)).unwrap();
        assert!(
            AnnotationStore::load(dir.path())
                .get(&uri[0])
                .unwrap()
                .rejected
        );
        assert_eq!(
            rejected.page(&uri, 0, 0).unwrap(),
            legacy.page(&uri, 0, 0).unwrap()
        );
        assert!(matches!(
            apply(AnnotationEdit::Photo(rejection)),
            Err(AnnotationError::Conflict)
        ));
        apply(AnnotationEdit::Photo(rejection.reversed())).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        let restored = apply(AnnotationEdit::Photo(rating.reversed())).unwrap();
        let page = restored.page(&uri, 0, 0).unwrap();
        assert_eq!((page.rating, page.color), (0, Some(ColorLabel::Green)));
        assert_eq!(page.markers, [marker]);

        apply(AnnotationEdit::Color {
            color: Some(ColorLabel::Blue),
        })
        .unwrap();
        apply(AnnotationEdit::Rating { rating: 4 }).unwrap();
        let previous = std::fs::read(&path).unwrap();
        for stale in [rating, color.reversed()] {
            assert!(matches!(
                apply(AnnotationEdit::Photo(stale)),
                Err(AnnotationError::Conflict)
            ));
        }
        let invalid = PhotoMarkChange::Rating {
            before: 4,
            after: 6,
        };
        assert!(matches!(
            apply(AnnotationEdit::Photo(invalid)),
            Err(AnnotationError::InvalidArgument)
        ));
        assert_eq!(std::fs::read(path).unwrap(), previous);
    }

    #[test]
    fn background_annotations_merge_and_reject_stale_delivery_or_cancelled_publication() {
        struct ByteLease(Arc<AtomicU64>, u64);
        impl Drop for ByteLease {
            fn drop(&mut self) {
                self.0.fetch_sub(self.1, Ordering::Relaxed);
            }
        }

        let dir = TestDir::new("annotation-worker");
        let target = AnnotationTarget::new(dir.path().to_path_buf());
        let used = Arc::new(AtomicU64::new(0));
        let reserve =
            |_: &str, bytes: u64| -> Result<Arc<dyn Any + Send + Sync>, AnnotationError> {
                used.fetch_add(bytes, Ordering::Relaxed);
                Ok(Arc::new(ByteLease(Arc::clone(&used), bytes)))
            };
        let media = dir.path().join("source.mp4");
        std::fs::write(&media, b"untouched source").unwrap();
        let uris = [MediaUri::Local(media.clone())];
        let first = target
            .transact(
                Some((&uris, &AnnotationEdit::Rating { rating: 4 })),
                "one",
                reserve,
                || Ok(()),
            )
            .unwrap();
        let second = target
            .transact(
                Some((
                    &uris,
                    &AnnotationEdit::Color {
                        color: Some(ColorLabel::Green),
                    },
                )),
                "two",
                reserve,
                || Ok(()),
            )
            .unwrap();
        let mut store = AnnotationStore::default();
        store.accept(second);
        store.accept(first);
        assert_eq!(store.get(&uris[0]).unwrap().rating, 4);
        assert_eq!(store.get(&uris[0]).unwrap().color, Some(ColorLabel::Green));
        let previous = std::fs::read(dir.path().join("annotations.json")).unwrap();
        let checks = Cell::new(0);
        let result = target.transact(
            Some((&uris, &AnnotationEdit::Rating { rating: 1 })),
            "one",
            reserve,
            || {
                checks.set(checks.get() + 1);
                if checks.get() > 1 {
                    Err(AnnotationError::Cancelled)
                } else {
                    Ok(())
                }
            },
        );
        assert!(matches!(result, Err(AnnotationError::Cancelled)));
        assert_eq!(
            std::fs::read(dir.path().join("annotations.json")).unwrap(),
            previous
        );
        let reloaded = target.transact(None, "one", reserve, || Ok(())).unwrap();
        let page = reloaded.page(&uris, 0, 0).unwrap();
        assert_eq!(page.rating, 4);
        assert!(reloaded.page(&uris, 1, 0).is_err());
        assert!(reloaded.page(&uris, 0, 1).is_err());
        let wire = serde_json::to_string(&page).unwrap();
        assert!(!wire.contains("source.mp4") && !wire.contains("path"));
        assert_eq!(std::fs::read(media).unwrap(), b"untouched source");
        let path = dir.join("annotations.json");
        let first_check = Cell::new(true);
        let result = target.transact(
            Some((&uris, &AnnotationEdit::Rating { rating: 3 })),
            "two",
            reserve,
            || {
                if !first_check.replace(false) {
                    std::fs::write(&path, b"external").unwrap();
                }
                Ok(())
            },
        );
        assert!(matches!(result, Err(AnnotationError::Io)));
        assert_eq!(std::fs::read(&path).unwrap(), b"external");
        drop((store, reloaded));
        assert_eq!(used.load(Ordering::Relaxed), 0);
    }
}
