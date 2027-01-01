//! M3-2k baseline. Measure the ordinary production worker before testing
//! the isolated tile component. No display, GPU or visible frame is measured.
#[path = "../../../tests/probes/photo_tiles/panorama.rs"]
mod panorama;

use iris_core::Session;
use iris_media::{Frame, Playback};
use panorama::{HEIGHT, WIDTH};
use std::{
    fs::File,
    sync::mpsc,
    time::{Duration, Instant},
};

#[test]
fn ordinary_panorama_preview_preserves_geometry_but_lacks_one_pixel_detail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stripes.bmp");
    panorama::write_to(File::create(&path).unwrap()).unwrap();
    let id = Session::default().begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let start = Instant::now();
    let worker = Playback::start(id, path, 0, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let update = worker.take().unwrap().unwrap();
    let first = start.elapsed();
    assert_eq!(update.id, id);
    assert!(update.state.still_image);
    assert_eq!(update.full_size, Some((WIDTH as u32, HEIGHT as u32)));
    let Some(Frame::Bgra {
        width,
        height,
        bgra,
    }) = update.frame
    else {
        panic!("expected a decoded still");
    };
    assert_eq!((width, height), (8192, 128));
    assert_eq!(bgra.len(), width as usize * height as usize * 4);

    // Project the area-averaged samples onto 30 native-size crops. This
    // measures CPU copy time, independent of the window's scaling filter.
    let mut crop = vec![[0; 4]; 256 * 128];
    let mut pans = [0; 30];
    for (step, elapsed) in pans.iter_mut().enumerate() {
        let left = 12_017 + step * 139;
        let top = 57 + step;
        let pan = Instant::now();
        for (index, pixel) in crop.iter_mut().enumerate() {
            let x = (left + index % 256) / 2;
            let y = (top + index / 256) / 2;
            let offset = (y * width as usize + x) * 4;
            pixel.copy_from_slice(&bgra[offset..offset + 4]);
        }
        *elapsed = pan.elapsed().as_micros();
        let mut mismatches = 0;
        for (index, &[blue, green, red, alpha]) in crop.iter().enumerate() {
            let x = left + index % 256;
            let y = top + index / 256;
            assert!(green.abs_diff(y as u8) <= 1);
            assert_eq!((red, alpha), ((x / 64) as u8, 255));
            assert!(matches!(blue, 127 | 128));
            mismatches += usize::from(blue != (x & 1) as u8 * 255);
        }
        assert_eq!(mismatches, crop.len());
    }
    let bytes = bgra.len();
    let stop = Instant::now();
    drop(bgra);
    worker.shutdown().unwrap();
    let released = stop.elapsed();
    println!(
        "M3-2k ordinary worker BGRA {width}x{height} first_us={} frame_bytes={bytes} \
         shutdown_us={} blue_mismatch_per_crop=32768/32768 pan_copy_us={pans:?}",
        first.as_micros(),
        released.as_micros(),
    );
}
