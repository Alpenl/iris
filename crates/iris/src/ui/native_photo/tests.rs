use super::*;
use futures::executor::block_on;
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use std::fs::{self, File};

struct Album(PathBuf);

impl Album {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("iris-album-{}-{label}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn add(&self, name: &str, value: u8) -> PathBuf {
        let path = self.0.join(name);
        PngEncoder::new(File::create_new(&path).unwrap())
            .write_image(&[value; 6], 2, 1, ExtendedColorType::Rgb8)
            .unwrap();
        path
    }

    fn replace(&self, path: &Path) {
        let original = fs::metadata(path).unwrap();
        let other = self.add("other.png", 2);
        let modified = original.modified().unwrap();
        File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        fs::remove_file(path).unwrap();
        fs::rename(other, path).unwrap();
        let current = fs::metadata(path).unwrap();
        assert_eq!(current.len(), original.len());
        assert_eq!(current.modified().unwrap(), modified);
    }
}

impl Drop for Album {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn load(photos: &NativePhotos, path: &Path) -> (Frame, bool) {
    let request = photos.request(path);
    let mut prepared = iris_core::player::prepare(path, None).unwrap();
    let result = block_on(request.resolve(&prepared)).unwrap();
    assert!(result.0.select(&mut prepared));
    result
}

fn media_path_identity(path: &Path) -> PathBuf {
    iris_core::media_uri::MediaUri::from(path)
        .as_local_path()
        .unwrap()
        .to_owned()
}

#[test]
fn opening_a_folder_uses_the_first_photos_header_and_native_pixels() {
    let album = Album::new("open-folder");
    let first = album.add("a.png", 1);
    album.add("b.png", 2);
    let photos = NativePhotos::default();
    let (frame, hit) = load(&photos, &album.0);
    assert!(!hit);
    assert_eq!(frame.version, FileVersion::read(&first).unwrap());
    assert_eq!(frame.pixels.source, (2, 1));
    let prepared = iris_core::player::prepare(&album.0, None).unwrap();
    album.replace(&first);
    assert!(block_on(photos.request(&album.0).resolve(&prepared)).is_none());
}

#[test]
fn a_replaced_or_removed_photo_never_promotes_the_old_pixels() {
    let album = Album::new("replace");
    let path = album.add("one.png", 1);
    let mut photos = NativePhotos::default();
    photos.install(load(&photos, &path), true);
    let old = photos.current_frame().unwrap().pixels.clone();
    assert!(load(&photos, &path).1);
    let request = photos.request(&path);
    let prepared = iris_core::player::prepare(&path, None).unwrap();
    album.replace(&path);
    assert!(block_on(request.resolve(&prepared)).is_none());
    let (fresh, hit) = load(&photos, &path);
    assert!(!hit && !Arc::ptr_eq(&fresh.pixels, &old));
    let request = photos.request(&path);
    fs::remove_file(&path).unwrap();
    assert!(block_on(request.resolve(&prepared)).is_none());
}

#[test]
fn privacy_preserves_only_visible_pixels_and_never_reinserts_them_as_a_neighbour() {
    let album = Album::new("private");
    let a = album.add("a.png", 10);
    let b = album.add("b.png", 11);
    let mut photos = NativePhotos::default();
    photos.install(load(&photos, &a), true);
    photos.compare =
        CompareState::Active(photos.pin(Some(OrientationTransform::IDENTITY)).unwrap());
    let pending = photos.request(&a);
    photos.clear_history();
    assert!(!pending.scope.live());
    assert!(photos.has_active() && !photos.comparing());
    assert!(photos.request(&a).cached.is_none());
    photos.install(load(&photos, &b), true);
    assert!(photos.cache.frames.is_empty() && photos.request(&a).cached.is_none());
    photos.install(load(&photos, &a), false);
    assert!(photos.cache.frames.is_empty() && photos.request(&a).cached.is_none());
}

#[test]
fn completed_prefetch_never_duplicates_visible_or_cached_paths() {
    let album = Album::new("prefetch-dedup");
    let a = album.add("a.png", 10);
    let b = album.add("b.png", 11);
    let mut photos = NativePhotos::default();
    let (frame_a, _) = load(&photos, &a);
    photos.install((frame_a.clone(), false), true);

    // A completion racing with navigation must not leave a neighbour copy of
    // the frame that is already on screen.
    photos.cache.frames.push_back(frame_a.clone());
    photos.cache_prefetched(frame_a.clone());
    assert!(photos.cache.frames.is_empty());

    photos.install(load(&photos, &b), true);
    photos.cache_prefetched(frame_a.clone());
    photos.cache_prefetched(frame_a);
    assert_eq!(
        photos
            .cache
            .frames
            .iter()
            .filter(|frame| media_path_identity(&frame.path) == media_path_identity(&a))
            .count(),
        1
    );
}

#[test]
fn cancel_while_a_reference_sharpens_allows_the_next_page_to_retry() {
    let album = Album::new("pin");
    let mut photos = NativePhotos::default();
    photos.install(load(&photos, &album.add("one.png", 8)), true);
    photos.compare =
        CompareState::Active(photos.pin(Some(OrientationTransform::IDENTITY)).unwrap());
    let pending = photos.scope.clone();
    let pin = photos.compare.reference_mut().unwrap();
    assert!(needs_upgrade(4096, 1024, &mut pin.requested));
    assert!(!needs_upgrade(4096, 1024, &mut pin.requested));
    photos.cancel();
    assert!(!pending.live());
    let pin = photos.compare.reference_mut().unwrap();
    assert!(needs_upgrade(4096, 1024, &mut pin.requested));
    assert!(!needs_upgrade(1024, 1024, &mut pin.requested));
    assert!(needs_upgrade(4096, 1024, &mut pin.requested));
    let next = Album::new("unrelated");
    photos.install(load(&photos, &next.add("one.png", 9)), true);
    assert!(!photos.comparing());
}

#[test]
fn stale_upgrade_completion_cannot_clear_a_new_request() {
    let album = Album::new("upgrade-slots");
    let path = album.add("reference.png", 12);
    let mut photos = NativePhotos::default();
    photos.install(load(&photos, &path), true);
    let old = photos.begin_upgrade();
    photos.cancel();
    let current = photos.begin_upgrade();
    photos.active.as_mut().unwrap().requested = 4096;

    assert!(!photos.complete_upgrade(old));
    assert!(photos.upgrade.in_flight);
    assert_eq!(photos.active.as_ref().unwrap().requested, 4096);
    assert!(photos.complete_upgrade(current));
    photos.reset_upgrade_request(false);
    assert!(!photos.upgrade.in_flight);
    assert_eq!(photos.active.as_ref().unwrap().requested, 0);

    photos.compare =
        CompareState::Active(photos.pin(Some(OrientationTransform::IDENTITY)).unwrap());
    photos.compare.reference_mut().unwrap().requested = 4096;
    photos.reset_upgrade_request(true);
    assert_eq!(photos.compare.reference().unwrap().requested, 0);
}

#[test]
fn animated_queue_never_reuses_a_frame_and_stills_decode_natively() {
    let album = Album::new("motion");
    let animation = album.0.join("motion.gif");
    {
        let mut encoder =
            image::codecs::gif::GifEncoder::new(File::create_new(&animation).unwrap());
        for color in [[255, 0, 0, 255], [0, 255, 0, 255]] {
            encoder
                .encode_frame(image::Frame::new(image::RgbaImage::from_pixel(
                    8,
                    4,
                    image::Rgba(color),
                )))
                .unwrap();
        }
    }
    let still = album.add("still.png", 20);
    let mut photos = NativePhotos::default();
    let mut queue =
        iris_core::player::prepare_queue(vec![animation.clone(), still.clone()]).unwrap();
    let pending = photos.request(&animation);
    let decoded = block_on(photos.request(&animation).decode_open(&queue)).unwrap();
    assert!(decoded.frame.animated && decoded.frame.select(&mut queue));
    photos.install((decoded.frame, false), true);
    assert!(
        photos.pin(Some(OrientationTransform::IDENTITY)).is_none(),
        "animated frames must not be pinned as comparison references"
    );
    assert!(photos.request(&animation).cached.is_none());
    photos.cancel();
    assert!(block_on(pending.decode_open(&queue)).is_none());
    photos.install(load(&photos, &still), true);
    assert!(photos.cache.frames.is_empty());
    let prepared = iris_core::player::prepare(&still, None).unwrap();
    let still_decoded = block_on(photos.request(&still).decode_open(&prepared)).unwrap();
    assert!(!still_decoded.frame.animated);
}

#[test]
fn a_hundred_superseded_requests_and_window_drop_fence_queued_decodes() {
    let album = Album::new("burst");
    let path = album.add("test.png", 7);
    let mut photos = NativePhotos::default();
    let lock = photos.scope.lock.clone();
    let held = block_on(lock.lock());
    block_on(async {
        let mut queued = Vec::new();
        for i in 0..=100 {
            let worker = photos.scope.clone();
            let target = path.clone();
            let mut job = Box::pin(async move { worker.decode(target, PREVIEW, None, None).await });
            assert!(futures::poll!(&mut job).is_pending());
            queued.push(job);
            if i < 100 {
                photos.cancel();
            }
        }
        assert_eq!(photos.cache.cancelled, 100);
        assert!(photos.scope.live());
        drop(photos);
        drop(held);
        // Even in reverse completion order no old page can publish a frame.
        for job in queued.into_iter().rev() {
            assert!(job.await.is_none());
        }
    });
}

#[test]
fn verified_previews_decode_natively_and_never_accept_renamed_photos() {
    let album = Album::new("previews");
    let photos = NativePhotos::default();
    for (name, source) in [("plain.jxl", (192, 128)), ("right.dng", (256, 384))] {
        let path = album.0.join(name);
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/preview")
            .join(name);
        fs::copy(fixture, &path).unwrap();
        let mut queue = iris_core::player::prepare_queue(vec![path.clone()]).unwrap();
        let decoded = block_on(photos.request(&path).decode_open(&queue)).unwrap();
        assert_eq!(decoded.frame.pixels.source, source);
        assert!(!decoded.frame.animated);
        assert!(decoded.frame.select(&mut queue));
        assert!(!queue.select_preview((1, 1), 9, (1, 1)));
        assert!(!queue.select_preview((2, 1), 6, (2, 1)));
        assert!(decoded.frame.select(&mut queue));
        fs::write(&path, b"damaged").unwrap();
        assert!(block_on(photos.request(&path).decode_open(&queue)).is_none());
    }
    for name in ["fake.JXL", "fake.DNG", "fake.CR2", "fake.NEF", "fake.ARW"] {
        let path = album.add(name, 100);
        let mut item = iris_core::player::prepare(&path, None).unwrap();
        assert!(block_on(photos.request(&path).decode_open(&item)).is_none());
        assert!(platform::decode_thumbnail(&path, 64).is_none());
        assert!(!item.select_native_photo((2, 1)));
    }
}

#[test]
fn unopened_window_cancels_its_first_decode() {
    let (launch, request) = LaunchDecode::begin();
    assert!(request.scope.live());
    drop(launch);
    assert!(!request.scope.live());
}

#[test]
fn first_decode_adopts_window_cancellation_and_codec_lock() {
    let album = Album::new("launch");
    let path = album.add("first.png", 8);
    let prepared = iris_core::player::prepare(&path, None).unwrap();
    let (launch, request) = LaunchDecode::begin();
    let scope = request.scope.clone();
    let decoded = block_on(request.decode_open(&prepared)).unwrap();
    let mut photos = NativePhotos::default();
    launch.attach(&mut photos);
    assert!(scope.live());
    assert!(Arc::ptr_eq(&scope.lock, &photos.scope.lock));
    assert!(
        decoded
            .frame
            .select(&mut iris_core::player::prepare(&path, None).unwrap())
    );
    photos.clear_history();
    assert!(!scope.live());
    assert!(photos.request(&path).scope.live());

    let (launch, request) = LaunchDecode::begin();
    launch.attach(&mut photos);
    photos.cancel();
    assert!(block_on(request.decode_open(&prepared)).is_none());
    let (launch, request) = LaunchDecode::begin();
    launch.attach(&mut photos);
    drop(photos);
    assert!(!request.scope.live());
}

#[test]
fn pending_compare_promotes_only_when_distinct_same_folder_target_commits() {
    let album = Album::new("pending-compare");
    let a = album.add("a.png", 10);
    let b = album.add("b.png", 20);
    let other = Album::new("pending-compare-other");
    let c = other.add("c.png", 30);

    let mut photos = NativePhotos::default();
    photos.install(load(&photos, &a), true);
    let pin = photos.pin(Some(OrientationTransform::IDENTITY)).unwrap();
    photos.stage_compare(42, pin);

    // While target B is loading, compare is pending (never flashing A|A split).
    assert!(!photos.comparing());
    assert!(photos.comparing_or_pending());
    assert!(photos.has_pending_compare(42));
    assert!(photos.compare_labels_for(Some(&a)).is_none());

    // Failure or cancellation clears pending compare without sticking in A|A.
    photos.clear_pending_compare();
    assert!(!photos.comparing() && !photos.comparing_or_pending());

    // Mismatched generation or re-opening A never promotes to A|A.
    let pin = photos.pin(Some(OrientationTransform::IDENTITY)).unwrap();
    photos.stage_compare(43, pin);
    photos.install_for_generation(load(&photos, &a), true, Some(43));
    assert!(!photos.comparing());

    let pin = photos.pin(Some(OrientationTransform::IDENTITY)).unwrap();
    photos.stage_compare(44, pin);
    photos.install_for_generation(load(&photos, &b), true, Some(999));
    assert!(!photos.comparing());

    // Cross-folder target never promotes.
    photos.install(load(&photos, &a), true);
    let pin = photos.pin(Some(OrientationTransform::IDENTITY)).unwrap();
    photos.stage_compare(45, pin);
    photos.install_for_generation(load(&photos, &c), true, Some(45));
    assert!(!photos.comparing());

    // Matching generation + distinct same-folder B promotes cleanly to Active A|B.
    photos.install(load(&photos, &a), true);
    let pin = photos.pin(Some(OrientationTransform::IDENTITY)).unwrap();
    photos.stage_compare(46, pin);
    photos.install_for_generation(load(&photos, &b), true, Some(46));
    let a_id = media_path_identity(&a);
    let b_id = media_path_identity(&b);
    assert!(photos.comparing());
    assert_eq!(
        photos.compare_labels_for(Some(&b_id)),
        Some(["a.png".to_owned(), "b.png".to_owned()])
    );
    // Labels never appear for a mismatched session path (e.g. during fallback loading cover).
    assert!(photos.compare_labels_for(Some(&a_id)).is_none());
    assert!(photos.compare_labels_for(None).is_none());
}

#[test]
fn fallback_photo_preserves_album_state_and_non_photo_clear_resets_even_without_active_frame() {
    let album = Album::new("fallback-reset");
    let a = album.add("a.png", 10);
    let b = album.add("b.png", 20);
    let hdr = media_path_identity(&album.0.join("hdr.avif"));
    let b_id = media_path_identity(&b);

    let mut photos = NativePhotos::default();
    photos.install(load(&photos, &a), true);
    photos.install(load(&photos, &b), true);
    photos.keep_view = true;
    photos.direction = 1;
    let pin = photos.pin(Some(OrientationTransform::IDENTITY)).unwrap();
    photos.compare = CompareState::Active(pin);
    assert_eq!(photos.cache.frames.len(), 1);

    // Stepping from native B to same-folder mpv-fallback photo `hdr.avif`
    // clears active plane & compare, retains B + A in cache, and keeps `keep_view`/`direction`.
    assert!(photos.release_active_for_fallback(Some(&hdr)));
    assert!(!photos.has_active());
    assert!(!photos.comparing());
    assert!(photos.keep_view);
    assert_eq!(photos.direction, 1);
    assert!(photos.is_reusable());
    assert_eq!(photos.cache.frames.len(), 2);

    // GPU rejection of the SAME photo (`PhotoRecovered`) does not re-cache the rejected plane.
    photos.install(load(&photos, &b), true);
    let before = photos.cache.frames.len();
    assert!(photos.release_active_for_fallback(Some(&b_id)));
    assert_eq!(photos.cache.frames.len(), before);
    assert!(photos.keep_view);
    assert_eq!(photos.direction, 1);

    // Leaving photo playback for Video/Audio clears `direction` and cache even when
    // `active` is already `None` (mpv-fallback photo -> Video/Audio), while preserving
    // the remembered `keep_view` preference.
    assert!(!photos.has_active());
    photos.clear_viewer();
    assert!(photos.keep_view);
    assert_eq!(photos.direction, 0);
    assert!(photos.cache.frames.is_empty());
}

#[test]
fn evicting_trashed_photo_clears_active_compare_and_cache_without_recaching() {
    let album = Album::new("trash-evict");
    let a = album.add("a.png", 10);
    let b = album.add("b.png", 10);
    let c = album.add("c.png", 10);
    let a_id = media_path_identity(&a);
    let b_id = media_path_identity(&b);

    let mut photos = NativePhotos::default();
    photos.set_reusable(true);
    photos.install(load(&photos, &a), true);
    photos.install(load(&photos, &b), true);
    let pin = photos.pin(Some(OrientationTransform::IDENTITY)).unwrap();
    photos.compare = CompareState::Active(pin);
    assert!(photos.has_active());
    assert!(photos.comparing());
    assert_eq!(photos.cache.frames.len(), 1);

    // Evicting the active photo (`b`) drops active plane and matching compare pin, and installing
    // the next photo (`c`) must not push `b` back into the neighbor cache.
    assert!(photos.evict_trashed_path(&b_id));
    assert!(!photos.has_active());
    assert!(!photos.comparing());
    photos.install(load(&photos, &c), true);
    assert!(photos.cache.frames.iter().all(|f| f.path != b_id));

    // Evicting a cached neighbor (`a`) removes it from `cache.frames` without clearing `c`.
    assert!(!photos.evict_trashed_path(&a_id));
    assert!(photos.has_active());
    assert!(photos.cache.frames.iter().all(|f| f.path != a_id));
}
