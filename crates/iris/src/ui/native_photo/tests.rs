use super::*;
use futures::executor::block_on;
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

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
    let uri = MediaUri::Local(path.to_path_buf());
    let request = photos.request(&uri);
    let mut prepared = iris_core::player::prepare(path, None).unwrap();
    let result = block_on(request.resolve(&prepared)).unwrap();
    assert!(result.0.select(&mut prepared));
    result
}

fn media_uri_identity(path: &Path) -> MediaUri {
    MediaUri::from(path)
}

#[test]
fn opening_a_folder_uses_the_first_photos_header_and_native_pixels() {
    let album = Album::new("open-folder");
    let first = album.add("a.png", 1);
    album.add("b.png", 2);
    let photos = NativePhotos::default();
    let (frame, hit) = load(&photos, &album.0);
    assert!(!hit);
    assert_eq!(frame.version, FileVersion::read(&first));
    assert_eq!(frame.pixels.source, (2, 1));
    let prepared = iris_core::player::prepare(&album.0, None).unwrap();
    album.replace(&first);
    assert!(
        block_on(
            photos
                .request(&MediaUri::Local(album.0.clone()))
                .resolve(&prepared)
        )
        .is_none()
    );
}

#[test]
fn a_replaced_or_removed_photo_never_promotes_the_old_pixels() {
    let album = Album::new("replace");
    let path = album.add("one.png", 1);
    let uri = MediaUri::Local(path.clone());
    let mut photos = NativePhotos::default();
    photos.install(load(&photos, &path), true);
    let old = photos.current_frame().unwrap().pixels.clone();
    assert!(load(&photos, &path).1);
    let request = photos.request(&uri);
    let prepared = iris_core::player::prepare(&path, None).unwrap();
    album.replace(&path);
    assert!(block_on(request.resolve(&prepared)).is_none());
    let (fresh, hit) = load(&photos, &path);
    assert!(!hit && !Arc::ptr_eq(&fresh.pixels, &old));
    let request = photos.request(&uri);
    fs::remove_file(&path).unwrap();
    assert!(block_on(request.resolve(&prepared)).is_none());
}

#[test]
fn thumbnail_retries_a_replacement_once_without_publishing_changed_pixels() {
    let album = Album::new("thumbnail-version");
    let path = album.add("photo.png", 1);
    let uri = MediaUri::Local(path.clone());
    for edits in 0..=2 {
        let mut attempts = 0;
        let (version, decoded) = decode_thumbnail(&uri, None, |current| {
            assert_eq!(current, backing_version(&uri).as_ref());
            let image = platform::decode_thumbnail_uri(&uri, 240, current);
            attempts += 1;
            if attempts <= edits {
                album.replace(&path);
            }
            image
        });
        assert_eq!(attempts, if edits == 0 { 1 } else { 2 });
        assert_eq!(decoded.is_some(), edits < 2);
        if edits < 2 {
            assert_eq!(version, backing_version(&uri));
        } else {
            let recovered = decode_thumbnail(&uri, Some((version, decoded)), |current| {
                platform::decode_thumbnail_uri(&uri, 240, current)
            });
            assert_eq!(recovered.0, backing_version(&uri));
            assert!(recovered.1.is_some());
        }
    }
    let mut failures = 0;
    assert!(
        decode_thumbnail(&uri, None, |_| {
            failures += 1;
            None
        })
        .1
        .is_none()
    );
    assert_eq!(failures, 1);
}

#[test]
fn refocusing_a_playlist_photo_reuses_only_the_current_file_version() {
    let album = Album::new("playlist-recheck");
    let path = album.add("photo.png", 1);
    let uri = MediaUri::Local(path.clone());
    let other = MediaUri::Local(album.add("another.png", 3));
    let mut thumbs = crate::ui::state::ThumbCache::default();
    let mut focus = |expected_decodes| {
        thumbs.focus_playlist(Some(other.clone()));
        thumbs.focus_playlist(Some(uri.clone()));
        assert!(thumbs.playlist_loading(&uri));
        assert!(thumbs.playlist_image(&uri).is_none());
        let (id, target) = thumbs.pop_next_batch().pop().unwrap();
        assert_eq!(target, uri);
        assert_eq!(thumbs.decode_edge(&uri), 240);
        let mut decodes = 0;
        let (version, image) = decode_thumbnail(&uri, thumbs.preview_to_check(&uri), |current| {
            decodes += 1;
            platform::decode_thumbnail_uri(&uri, 240, current)
        });
        assert_eq!(version, backing_version(&uri));
        assert_eq!(decodes, expected_decodes);
        assert!(thumbs.finish(id, target, version, image));
        thumbs.focus_playlist(Some(uri.clone()));
        assert!(!thumbs.playlist_loading(&uri));
        assert!(thumbs.pop_next_batch().is_empty());
        (thumbs.image_revision(), thumbs.playlist_image(&uri))
    };

    let (rev, first) = focus(1);
    let first = first.unwrap();
    let (same_rev, same) = focus(0);
    assert_eq!(rev, same_rev);
    assert!(Arc::ptr_eq(&first, &same.unwrap()));
    album.replace(&path);
    let (new_rev, replacement) = focus(1);
    assert_ne!(rev, new_rev);
    assert!(!Arc::ptr_eq(&first, &replacement.unwrap()));

    // A failed decode is also scoped to one file version.
    fs::write(&path, b"broken").unwrap();
    assert!(focus(1).1.is_none());
    assert!(focus(0).1.is_none());
    fs::remove_file(&path).unwrap();
    assert!(focus(1).1.is_none());
    assert!(focus(0).1.is_none());
    album.add("photo.png", 4);
    assert!(focus(1).1.is_some());
}

#[test]
fn privacy_preserves_only_visible_pixels_and_never_reinserts_them_as_a_neighbour() {
    let album = Album::new("private");
    let a = album.add("a.png", 10);
    let b = album.add("b.png", 11);
    let a_uri = MediaUri::Local(a.clone());
    let mut photos = NativePhotos::default();
    photos.install(load(&photos, &a), true);
    photos.compare =
        CompareState::Active(photos.pin(Some(OrientationTransform::IDENTITY)).unwrap());
    let pending = photos.request(&a_uri);
    photos.clear_history();
    assert!(!pending.scope.live());
    assert!(photos.has_active() && !photos.comparing());
    assert!(photos.request(&a_uri).cached.is_none());
    photos.install(load(&photos, &b), true);
    assert!(photos.cache.frames.is_empty() && photos.request(&a_uri).cached.is_none());
    photos.install(load(&photos, &a), false);
    assert!(photos.cache.frames.is_empty() && photos.request(&a_uri).cached.is_none());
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
            .filter(|frame| frame.uri == media_uri_identity(&a))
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

fn write_gif(out: impl Write, (width, height): (u32, u32), colors: [[u8; 4]; 2]) {
    let mut encoder = image::codecs::gif::GifEncoder::new(out);
    for color in colors {
        let pixels = image::RgbaImage::from_pixel(width, height, image::Rgba(color));
        encoder.encode_frame(image::Frame::new(pixels)).unwrap();
    }
}

#[test]
fn animated_queue_never_reuses_a_frame_and_stills_decode_natively() {
    let album = Album::new("motion");
    let animation = album.0.join("motion.gif");
    write_gif(
        File::create_new(&animation).unwrap(),
        (8, 4),
        [[255, 0, 0, 255], [0, 255, 0, 255]],
    );
    let still = album.add("still.png", 20);
    let anim_uri = MediaUri::Local(animation.clone());
    let still_uri = MediaUri::Local(still.clone());
    let mut photos = NativePhotos::default();
    let mut queue =
        iris_core::player::prepare_queue(vec![animation.clone(), still.clone()]).unwrap();
    let pending = photos.request(&anim_uri);
    let decoded = block_on(photos.request(&anim_uri).decode_open(&queue)).unwrap();
    assert!(decoded.frame.animated && decoded.frame.select(&mut queue));
    photos.install((decoded.frame, false), true);
    assert!(
        photos.pin(Some(OrientationTransform::IDENTITY)).is_none(),
        "animated frames must not be pinned as comparison references"
    );
    assert!(photos.request(&anim_uri).cached.is_none());
    photos.cancel();
    assert!(block_on(pending.decode_open(&queue)).is_none());
    photos.install(load(&photos, &still), true);
    assert!(photos.cache.frames.is_empty());
    let prepared = iris_core::player::prepare(&still, None).unwrap();
    let still_decoded = block_on(photos.request(&still_uri).decode_open(&prepared)).unwrap();
    assert!(!still_decoded.frame.animated);
}

#[test]
fn prefetch_only_decodes_reusable_archive_pages() {
    let album = Album::new("prefetch-version");
    let png = fs::read(album.add("page.png", 7)).unwrap();
    // A ZIP stream outside the versioned archive formats exercises the same
    // missing-version path as a remote mount without reading any network file.
    let unversioned = album.0.join("pages.dat");
    write_stored_zip(&unversioned, &[("01.png", &png)]);
    let scope = DecodeScope::default();
    let page = MediaUri::archive(&unversioned, "01.png");
    assert!(backing_version(&page).is_none());
    let prefetch = |uri| scope.prefetch_locked(uri, scope.lock.try_lock_owned().unwrap());
    assert!(prefetch(page.clone()).is_none());
    // A foreground request can still explicitly decode the same bytes.
    assert!(block_on(scope.decode_uri(page, PREVIEW, None, None)).is_some());
    let versioned = album.0.join("pages.cbz");
    fs::rename(unversioned, &versioned).unwrap();
    let uri = MediaUri::archive(&versioned, "01.png");
    let frame = prefetch(uri.clone()).unwrap();
    assert_eq!(frame.version, backing_version(&uri));
    assert_eq!(frame.pixels.source, (2, 1));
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
            let target = MediaUri::Local(path.clone());
            let mut job =
                Box::pin(async move { worker.decode_uri(target, PREVIEW, None, None).await });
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
        let uri = MediaUri::Local(path.clone());
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/preview")
            .join(name);
        fs::copy(fixture, &path).unwrap();
        let mut queue = iris_core::player::prepare_queue(vec![path.clone()]).unwrap();
        let decoded = block_on(photos.request(&uri).decode_open(&queue)).unwrap();
        assert_eq!(decoded.frame.pixels.source, source);
        assert!(!decoded.frame.animated);
        assert!(decoded.frame.select(&mut queue));
        assert!(!queue.select_preview((1, 1), 9, (1, 1)));
        assert!(!queue.select_preview((2, 1), 6, (2, 1)));
        assert!(decoded.frame.select(&mut queue));
        fs::write(&path, b"damaged").unwrap();
        assert!(block_on(photos.request(&uri).decode_open(&queue)).is_none());
    }
    for name in ["fake.JXL", "fake.DNG", "fake.CR2", "fake.NEF", "fake.ARW"] {
        let path = album.add(name, 100);
        let uri = MediaUri::Local(path.clone());
        let mut item = iris_core::player::prepare(&path, None).unwrap();
        assert!(block_on(photos.request(&uri).decode_open(&item)).is_none());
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
    let uri = MediaUri::Local(path.clone());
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
    assert!(photos.request(&uri).scope.live());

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
    let a_id = media_uri_identity(&a);
    let b_id = media_uri_identity(&b);

    let mut photos = NativePhotos::default();
    photos.install(load(&photos, &a), true);
    let pin = photos.pin(Some(OrientationTransform::IDENTITY)).unwrap();
    photos.stage_compare(42, pin);

    // While target B is loading, compare is pending (never flashing A|A split).
    assert!(!photos.comparing());
    assert!(photos.comparing_or_pending());
    assert!(photos.has_pending_compare(42));
    assert!(photos.compare_labels_for(Some(&a_id)).is_none());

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
    assert!(photos.comparing());
    assert_eq!(
        photos.compare_labels_for(Some(&b_id)),
        Some(["a.png".to_owned(), "b.png".to_owned()])
    );
    // Labels never appear for a mismatched session URI (e.g. during fallback loading cover).
    assert!(photos.compare_labels_for(Some(&a_id)).is_none());
    assert!(photos.compare_labels_for(None).is_none());
}

#[test]
fn fallback_photo_preserves_album_state_and_non_photo_clear_resets_even_without_active_frame() {
    let album = Album::new("fallback-reset");
    let a = album.add("a.png", 10);
    let b = album.add("b.png", 20);
    let hdr = media_uri_identity(&album.0.join("hdr.avif"));
    let b_id = media_uri_identity(&b);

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

fn write_stored_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, data) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap();
}

#[test]
fn archive_photos_decode_and_thumbnail_in_memory_with_zero_temp_files() {
    let album = Album::new("archive-native-photo");
    let mut png_a = Vec::new();
    PngEncoder::new(&mut png_a)
        .write_image(&[240, 20, 30, 10, 200, 40], 2, 1, ExtendedColorType::Rgb8)
        .unwrap();
    let mut png_b = Vec::new();
    PngEncoder::new(&mut png_b)
        .write_image(&[10, 40, 220, 80, 90, 100], 2, 1, ExtendedColorType::Rgb8)
        .unwrap();
    let mut gif_anim = Vec::new();
    write_gif(&mut gif_anim, (4, 3), [[255, 0, 0, 255], [0, 0, 255, 255]]);

    let cbz = album.0.join("book.cbz");
    write_stored_zip(
        &cbz,
        &[
            ("01.png", &png_a),
            ("02.png", &png_b),
            ("03.gif", &gif_anim),
        ],
    );
    let snapshot_before: Vec<_> = fs::read_dir(&album.0)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();

    let mut photos = NativePhotos::default();
    let mut prepared = iris_core::player::prepare(&cbz, None).unwrap();
    let target_uri = prepared.target_uri().unwrap();
    assert!(target_uri.is_archive());
    let decoded = block_on(photos.request(&target_uri).decode_open(&prepared)).unwrap();
    assert!(!decoded.frame.animated);
    assert_eq!(decoded.frame.pixels.source, (2, 1));
    assert!(decoded.frame.select(&mut prepared));
    photos.install((decoded.frame, false), true);
    let (_, hit) = block_on(photos.request(&target_uri).resolve(&prepared)).unwrap();
    assert!(hit);

    // Same-archive comparison promotion and cache lookup work identically to local folders.
    let uri_b = MediaUri::archive(&cbz, "02.png");
    let pin = photos.pin(Some(OrientationTransform::IDENTITY)).unwrap();
    photos.stage_compare(77, pin);
    let directory = prepared.directory().as_archive().unwrap();
    let mut prep_b =
        iris_core::player::prepare_archive(&cbz, Some("02.png"), Some(directory.clone())).unwrap();
    assert!(Arc::ptr_eq(
        directory,
        prep_b.directory().as_archive().unwrap()
    ));
    let upgraded = block_on(photos.scope.decode_uri(
        uri_b.clone(),
        PREVIEW * 2,
        prep_b.photo_version(),
        Some((2, 1)),
    ))
    .unwrap();
    assert_eq!(upgraded.version, directory.version);
    let dec_b = block_on(photos.request(&uri_b).decode_open(&prep_b)).unwrap();
    assert!(dec_b.frame.select(&mut prep_b));
    photos.install_for_generation((dec_b.frame, false), true, Some(77));
    assert!(photos.comparing());
    assert_eq!(
        photos.compare_labels_for(Some(&uri_b)),
        Some(["01.png".to_owned(), "02.png".to_owned()])
    );

    // Animated GIF inside archive decodes natively from memory without temp files.
    let uri_gif = MediaUri::archive(&cbz, "03.gif");
    let mut prep_gif = iris_core::player::prepare_archive(&cbz, Some("03.gif"), None).unwrap();
    let dec_gif = block_on(photos.request(&uri_gif).decode_open(&prep_gif)).unwrap();
    assert!(dec_gif.frame.animated);
    assert_eq!(dec_gif.frame.pixels.source, (4, 3));
    assert!(dec_gif.frame.select(&mut prep_gif));

    // Thumbnail decode from archive URI works purely in memory.
    let thumb = platform::decode_thumbnail_uri(&uri_b, 160, prep_b.photo_version())
        .expect("archive thumbnail decode");
    assert_eq!(thumb.size(0).width, gpui::DevicePixels(2));
    assert_eq!(thumb.size(0).height, gpui::DevicePixels(1));

    let snapshot_after: Vec<_> = fs::read_dir(&album.0)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        snapshot_before, snapshot_after,
        "archive photo decode & thumbnailing must write zero temp files"
    );

    // Replacing a book invalidates every page, including an in-flight thumbnail.
    let mut thumbs = crate::ui::state::ThumbCache::default();
    thumbs.enqueue_window(vec![uri_b.clone(), target_uri.clone()]);
    let mut jobs = thumbs.pop_next_batch().into_iter();
    let (saved, page) = jobs.next().unwrap();
    let (late, other) = jobs.next().unwrap();
    assert!(thumbs.finish(saved, page, directory.version.clone(), Some(thumb.clone())));
    write_stored_zip(&cbz, &[("02.png", &png_a)]);
    assert!(block_on(photos.request(&uri_b).decode_open(&prep_b)).is_none());
    assert!(block_on(photos.request(&uri_gif).decode_open(&prep_gif)).is_none());
    thumbs.photo_opened(&uri_b, &FileVersion::read_archive(&cbz).unwrap());
    assert!(thumbs.get(&uri_b).is_none());
    assert!(!thumbs.finish(late, other, directory.version.clone(), Some(thumb)));
}

#[test]
fn evicting_trashed_photo_clears_active_compare_and_cache_without_recaching() {
    let album = Album::new("trash-evict");
    let a = album.add("a.png", 10);
    let b = album.add("b.png", 10);
    let c = album.add("c.png", 10);
    let a_uri = media_uri_identity(&a);
    let b_uri = media_uri_identity(&b);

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
    assert!(photos.evict_trashed_path(&b));
    assert!(!photos.has_active());
    assert!(!photos.comparing());
    photos.install(load(&photos, &c), true);
    assert!(photos.cache.frames.iter().all(|f| f.uri != b_uri));

    // Evicting a cached neighbor (`a`) removes it from `cache.frames` without clearing `c`.
    assert!(!photos.evict_trashed_path(&a));
    assert!(photos.has_active());
    assert!(photos.cache.frames.iter().all(|f| f.uri != a_uri));
}
