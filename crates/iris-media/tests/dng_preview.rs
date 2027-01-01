//! The synthetic DNG has THREE different images. Neither the 48 x 32 grey
//! TIFF thumbnail nor the 384 x 256 Bayer plane is the embedded JPEG.
use iris_base::rt::CancelToken;
use iris_core::Session;
use iris_media::{Frame, Playback, thumbnail};
use std::{path::Path, sync::mpsc, time::Duration};

#[test]
fn dng_uses_the_oriented_embedded_jpeg_and_reports_both_sizes() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/preview/right.dng")
        .canonicalize()
        .unwrap();
    let id = Session::default().begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let player = Playback::start(id, path.clone(), 32, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let update = player.take().unwrap().unwrap();
    player.shutdown().unwrap();
    assert_eq!(update.id, id);
    assert!(update.state.still_image && update.state.paused);
    let sensor = update.embedded_sensor.unwrap();
    assert_eq!(sensor.format, iris_media::RawFormat::Dng);
    assert_eq!(sensor.size, (256, 384));
    let Some(Frame::Bgra {
        width,
        height,
        bgra,
    }) = update.frame
    else {
        panic!("expected embedded JPEG")
    };
    assert_eq!((width, height), (128, 192));
    assert_eq!(bgra.len(), 128 * 192 * 4);
    let sample = |x: usize, y: usize| &bgra[4 * (y * 128 + x)..][..4];
    assert!(matches!(sample(32, 48), [0..=32, 0..=32, 220..=255, 255]));
    assert!(matches!(sample(96, 48), [220..=255, 0..=32, 0..=32, 255]));
    assert!(matches!(sample(32, 144), [0..=32, 220..=255, 0..=32, 255]));
    assert!(matches!(
        sample(96, 144),
        [0..=32, 220..=255, 220..=255, 255]
    ));
    let tile = thumbnail::load(&path, None, &CancelToken::new())
        .unwrap()
        .unwrap();
    assert_eq!(Some(tile.revision), update.still_revision);
    assert_eq!((tile.width, tile.height), (107, 160));
    assert!(matches!(
        &tile.bgra[4 * (40 * 107 + 27)..][..4],
        [0..=32, 0..=32, 220..=255, 255]
    ));
    // A reference image must not silently stand in for full sensor pixels.
    assert!(thumbnail::reference(&path, &CancelToken::new()).is_err());
}
