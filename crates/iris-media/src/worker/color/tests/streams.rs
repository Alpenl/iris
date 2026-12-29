//! Real paused switches between equal-sized tracks with distinct source
//! color. No audio device, installed encoder or window is required.
#[path = "../../../../tests/video_color/avc.rs"]
mod fixture;

use super::{Arc, Event, Format, Observation, SourceColor, Value};
use iris_mpv::{RenderHandle, render::SoftwareRenderer};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

fn movie() -> Vec<u8> {
    fn element(id: &[u8], bytes: &[u8]) -> Vec<u8> {
        let length = (0x1000_0000 | u32::try_from(bytes.len()).unwrap()).to_be_bytes();
        [id, &length, bytes].concat()
    }
    let info = [
        element(&[0x2a, 0xd7, 0xb1], &1_000_000_u32.to_be_bytes()),
        element(&[0x44, 0x89], &2000_f64.to_be_bytes()),
    ]
    .concat();
    let mut tracks = vec![];
    let mut frames = vec![];
    for (id, vui) in [(1, [0x9a, 0x80, 0x80, 0x80]), (2, [0x9b, 0x84, 0x88, 0x04])] {
        // A frame from the previous track cannot pass even if both output
        // paths expand the signal to the same RGB levels.
        let luma = if id == 1 { [16, 235] } else { [235, 16] };
        let [sps, pps, a, b] = fixture::units(vui, luma);
        // AVCDecoderConfigurationRecord with 4-byte NAL lengths.
        let mut config = vec![1, 66, 192, 10, 0xff, 0xe1];
        config.extend(u16::try_from(sps.len()).unwrap().to_be_bytes());
        config.extend(sps);
        config.push(1);
        config.extend(u16::try_from(pps.len()).unwrap().to_be_bytes());
        config.extend(pps);
        let video = [element(&[0xb0], &[32]), element(&[0xba], &[16])].concat();
        let track = [
            element(&[0xd7], &[id]),
            element(&[0x73, 0xc5], &[id]),
            element(&[0x83], &[1]),
            element(&[0x86], b"V_MPEG4/ISO/AVC"),
            element(&[0x63, 0xa2], &config),
            element(&[0xe0], &video),
        ]
        .concat();
        tracks.extend(element(&[0xae], &track));
        frames.push((id, [a, b]));
    }
    let mut cluster = element(&[0xe7], &[0]);
    for n in 0..50_u16 {
        for (id, pair) in &frames {
            let picture = &pair[usize::from(n % 2)];
            let mut packet = vec![0x80 | id];
            packet.extend((40 * n).to_be_bytes());
            packet.push(0x80);
            packet.extend(u32::try_from(picture.len()).unwrap().to_be_bytes());
            packet.extend_from_slice(picture);
            cluster.extend(element(&[0xa3], &packet));
        }
    }
    let segment = [
        element(&[0x15, 0x49, 0xa9, 0x66], &info),
        element(&[0x16, 0x54, 0xae, 0x6b], &tracks),
        element(&[0x1f, 0x43, 0xb6, 0x75], &cluster),
    ]
    .concat();
    let mut file = crate::timeline::CLIP[..40].to_vec();
    file.extend(element(&[0x18, 0x53, 0x80, 0x67], &segment));
    file
}

#[test]
fn switching_equal_sized_tracks_and_stopping_revoke_the_previous_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("same-size.mkv");
    std::fs::write(&path, movie()).unwrap();
    let mut client = crate::local::local_client().unwrap();
    client.set_option("ao", "null").unwrap();
    client.set_option("pause", "yes").unwrap();
    client.initialize().unwrap();
    client.observe_property(14, "vid", Format::Str).unwrap();
    let client = Arc::new(client);
    let mut renderer = SoftwareRenderer::new(RenderHandle::new(client.clone())).unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    renderer.set_update_callback(move || {
        let _ = tx.try_send(());
    });
    client
        .command(&["loadfile", path.to_str().unwrap()])
        .unwrap();
    let mut colors = Observation::default();
    let mut previous: Option<Arc<SourceColor>> = None;
    for track in ["1", "2", "1", "2", "1"] {
        if previous.is_some() {
            client.command(&["set", "vid", track]).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut selected = false;
        let mut pixels = None;
        let mut last_render = None;
        let current = loop {
            assert!(
                Instant::now() < deadline,
                "missing video track {track}: selected={selected} frame={pixels:?} last={last_render:?}"
            );
            while let Some(event) = client.wait_event(0.) {
                colors.observe(&client, &event);
                if let Event::PropertyChange {
                    name,
                    value: Value::Str(raw),
                    ..
                } = &event
                    && name == "vid"
                    && raw == track
                    && !selected
                {
                    assert!(colors.snapshot(true).is_none(), "retired decoder");
                    selected = true;
                }
            }
            if rx.recv_timeout(Duration::from_millis(8)).is_ok() && renderer.update() {
                let timed = renderer.next_is_video().unwrap();
                let image = renderer.render(32, 16).unwrap();
                renderer.report_swap();
                let left = image[4 * (8 * 32 + 8) + 1];
                let right = image[4 * (8 * 32 + 24) + 1];
                last_render = Some((timed, left, right));
                if timed && pixels.is_none() {
                    pixels = Some((left, right));
                }
            }
            // The vid event and the only paused frame arrive on different
            // channels. Neither an empty redraw nor a repeat selects a decoder.
            if selected && pixels.is_some() {
                colors.frame(&client);
            }
            if selected
                && colors.changed()
                && let Some(current) = colors.snapshot(true)
            {
                break current;
            }
        };
        if let Some(old) = previous {
            assert!(!old.same_track(&current));
        }
        let (left, right) = pixels.unwrap();
        let (primaries, transfer, matrix, range, dark, light) = if track == "1" {
            ("bt.709", "bt.1886", "bt.709", "limited", left, right)
        } else {
            ("bt.2020", "pq", "bt.2020-ncl", "full", right, left)
        };
        // Decode identity comes from the spatial pattern. Source range is
        // asserted separately below, not inferred from renderer RGB output.
        assert!(
            dark < 70 && light > 170,
            "track={track} left={left} right={right}"
        );
        assert_eq!(current.matrix, Some(matrix));
        assert_eq!(current.primaries, Some(primaries));
        assert_eq!(current.transfer, Some(transfer));
        assert_eq!(current.range, Some(range));
        previous = Some(current);
    }
    client.command(&["stop"]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "missing EndFile");
        if let Some(event) = client.wait_event(0.02) {
            colors.observe(&client, &event);
            if matches!(event, Event::EndFile { .. }) {
                assert!(colors.snapshot(true).is_none());
                break;
            }
        }
    }
    drop(renderer);
    drop(client);
    dir.close().unwrap();
}
