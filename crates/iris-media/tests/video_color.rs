//! Decode the same pixels with different H.264 VUI labels, and one
//! untagged Y4M. Neither renderer defaults nor the filename are evidence.
#[path = "video_color/avc.rs"]
mod fixture;

use iris_core::Session;
use iris_media::{Frame, Playback, SourceColor};
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

fn avc(vui: [u8; 4]) -> Vec<u8> {
    let [sps, pps, a, b] = fixture::units(vui, [16, 235]);
    let mut data = vec![];
    for unit in [&sps, &pps]
        .into_iter()
        .chain([&a, &b].into_iter().cycle().take(50))
    {
        data.extend([0, 0, 0, 1]);
        data.extend_from_slice(unit);
    }
    data
}

fn untagged() -> Vec<u8> {
    let mut data = b"YUV4MPEG2 W32 H16 F25:1 Ip A1:1 C420jpeg\n".to_vec();
    for _ in 0..50 {
        data.extend_from_slice(b"FRAME\n");
        for _ in 0..16 {
            data.extend([16; 16]);
            data.extend([235; 16]);
        }
        data.extend([128; 256]);
    }
    data
}

fn decode(session: &mut Session, name: &str, data: Vec<u8>) -> Arc<SourceColor> {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(name);
    std::fs::write(&path, data).unwrap();
    let id = session.begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let player = Playback::start(id, path, 0, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut pixels = false;
    let source = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "missing decoded source parameters");
        rx.recv_timeout(remaining).unwrap();
        let Some(update) = player.take() else {
            continue;
        };
        let update = update.unwrap();
        assert_eq!(id, update.id);
        assert!(session.observe(id, update.state));
        assert!(update.receipts.is_empty());
        if let Some(frame) = update.frame {
            match frame {
                Frame::Bgra {
                    width,
                    height,
                    bgra,
                } => {
                    assert_eq!((width, height), (32, 16));
                    let left = 4 * (32 * 8 + 8);
                    let right = left + 4 * 16;
                    assert!(
                        bgra[left + 1] < 70 && bgra[right + 1] > 170,
                        "decoded luma markers"
                    );
                    pixels = true;
                }
                #[cfg(target_os = "macos")]
                Frame::Surface(_) => panic!("expected software output"),
            }
        }
        if pixels && let Some(source) = update.source_color {
            assert!(update.state.can_step_frames && !update.state.still_image);
            break source;
        }
    };
    player.shutdown().unwrap();
    directory.close().unwrap();
    source
}

#[test]
fn decoded_source_color_follows_vui_and_does_not_invent_missing_tags() {
    let mut session = Session::default();
    // VUI primaries/transfer/matrix are 1/1/1, 9/16/9, 9/18/9.
    // libmpv reports the BT.709 transfer as BT.1886 at the decoder API.
    for (vui, primaries, transfer, matrix, range) in [
        (
            [0x9a, 0x80, 0x80, 0x80],
            "bt.709",
            "bt.1886",
            "bt.709",
            "limited",
        ),
        (
            [0x9b, 0x84, 0x88, 0x04],
            "bt.2020",
            "pq",
            "bt.2020-ncl",
            "full",
        ),
        (
            [0x9a, 0x84, 0x89, 0x04],
            "bt.2020",
            "hlg",
            "bt.2020-ncl",
            "limited",
        ),
    ] {
        let source = decode(&mut session, "source.h264", avc(vui));
        assert_eq!(source.pixel_format, Some("yuv420p"));
        assert_eq!(source.primaries, Some(primaries));
        assert_eq!(source.transfer, Some(transfer));
        assert_eq!(source.matrix, Some(matrix));
        assert_eq!(source.range, Some(range));
    }
    let source = decode(&mut session, "bt.2020-pq-full.y4m", untagged());
    assert_eq!(source.pixel_format, Some("yuv420p"));
    assert_eq!(source.primaries, None);
    assert_eq!(source.transfer, None);
    assert_eq!(source.matrix, None);
    assert_eq!(source.range, None);
}
