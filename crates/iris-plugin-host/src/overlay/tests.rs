use super::*;
use std::time::Instant;
fn cue(id: usize, start: u64) -> TimedCue {
    TimedCue {
        id: format!("cue.{id}"),
        start_ms: WireU64(start),
        duration_ms: WireU64(1000),
        layout: CueLayout::Scroll,
        content: CueContent::Text {
            text: "bounded".into(),
            size: 20,
            color: Default::default(),
            bold: false,
            opacity: None,
            bg: None,
        },
    }
}
fn blob(ledger: &Ledger, owner: &str, cues: &[TimedCue]) -> Arc<Blob> {
    Arc::new(
        Blob::new(
            ledger,
            owner,
            iris_core::bounded_json::encode(&cues, iris_api::v2::CHUNK_LIMIT).unwrap(),
        )
        .unwrap(),
    )
}
#[test]
fn whole_movie_pages_can_exceed_residency_but_not_bypass_shared_quotas() {
    let ledger = Ledger::default();
    let mut bank = OverlayBank::new(ledger.clone(), Id(1), Generation::default(), 0);
    for page in 0..5 {
        let data: Vec<_> = (page * 2000..(page + 1) * 2000)
            .map(|n| cue(n, 1000))
            .collect();
        bank.submit(CueSubmission {
            owner: "a",
            media: Id(1),
            generation: Generation::default(),
            name: "track",
            revision: Id(1),
            blob: &blob(&ledger, "a", &data),
            append: page != 0,
        })
        .unwrap();
    }
    assert_eq!(ledger.used(Some("a"), Resource::OverlayCues), 10_000);
    let one = blob(&ledger, "a", &[cue(10_001, 1000)]);
    assert_eq!(
        bank.submit(CueSubmission {
            owner: "a",
            media: Id(1),
            generation: Generation::default(),
            name: "another",
            revision: Id(1),
            blob: &one,
            append: false,
        }),
        Err(ErrorCode::QuotaExceeded)
    );
    let frame = bank.frame(1500, false, 1.).unwrap();
    assert_eq!(frame.cues.len(), 256);
    assert_eq!(frame.omitted, 9744);
    assert!(frame.animate);
    drop(frame);
    // Replacement can atomically exchange its own lease without double charging.
    bank.submit(CueSubmission {
        owner: "a",
        media: Id(1),
        generation: Generation::default(),
        name: "track",
        revision: Id(1),
        blob: &one,
        append: false,
    })
    .unwrap();
    assert_eq!(ledger.used(Some("a"), Resource::OverlayCues), 1);
    bank.advance(Id(1), Generation::default(), 60_000).unwrap();
    assert_eq!(ledger.used(Some("a"), Resource::OverlayCues), 0);
    let future = blob(&ledger, "a", &[cue(20_000, 61_000)]);
    bank.submit(CueSubmission {
        owner: "a",
        media: Id(1),
        generation: Generation::default(),
        name: "track",
        revision: Id(2),
        blob: &future,
        append: false,
    })
    .unwrap();
    assert_eq!(bank.frame(61_500, true, 1.).unwrap().cues.len(), 1);
    bank.revoke("a");
    drop((one, future, bank));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}
#[test]
fn window_and_seek_generation_reject_stale_or_far_future_submissions_without_truncation() {
    let ledger = Ledger::default();
    let generation = Generation::default();
    let mut bank = OverlayBank::new(ledger.clone(), Id(1), generation, 0);
    let too_far = blob(&ledger, "a", &[cue(1, 120_000)]);
    assert_eq!(
        bank.submit(CueSubmission {
            owner: "a",
            media: Id(1),
            generation,
            name: "track",
            revision: Id(1),
            blob: &too_far,
            append: false,
        }),
        Err(ErrorCode::OutOfWindow)
    );
    assert_eq!(ledger.used(None, Resource::OverlayCues), 0);
    let valid = blob(&ledger, "a", &[cue(2, 1000)]);
    assert_eq!(
        bank.submit(CueSubmission {
            owner: "b",
            media: Id(1),
            generation,
            name: "track",
            revision: Id(1),
            blob: &valid,
            append: false,
        }),
        Err(ErrorCode::Denied)
    );
    bank.submit(CueSubmission {
        owner: "a",
        media: Id(1),
        generation,
        name: "track",
        revision: Id(1),
        blob: &valid,
        append: false,
    })
    .unwrap();
    let paused = bank.frame(1500, true, 1.).unwrap();
    assert!(!paused.animate);
    assert!(paused.next_change.is_none());
    drop(paused);
    let future = bank.frame(0, false, 2.).unwrap();
    assert!(future.cues.is_empty());
    assert!(!future.animate);
    assert_eq!(future.next_change, Some(Duration::from_millis(500)));
    drop(future);
    let seek = Generation {
        seek: Id(1),
        ..generation
    };
    bank.advance(Id(1), seek, 1000).unwrap();
    assert_eq!(ledger.used(None, Resource::OverlayCues), 0);
    assert_eq!(
        bank.submit(CueSubmission {
            owner: "a",
            media: Id(1),
            generation,
            name: "track",
            revision: Id(1),
            blob: &valid,
            append: false,
        }),
        Err(ErrorCode::StaleHandle)
    );
    let empty = bank.frame(1500, false, 1.).unwrap();
    assert!(!empty.animate);
    assert!(empty.next_change.is_none());
}
#[test]
fn exact_millisecond_seeks_round_trip_without_activating_the_next_cue_early() {
    let mut clock = OverlayClock::default();
    let now = Instant::now();
    for ms in [1_001_u64, 1_500, 2_002, 60_001] {
        let at = ms as f64 / 1000.;
        clock.update(at, 1.01, true, false, at, now);
        assert_eq!(clock.position_ms(now), ms);
        clock.update(at.next_down(), 1., true, false, at, now);
        assert_eq!(clock.position_ms(now), ms - 1);
    }
}

#[test]
fn host_clock_interpolates_without_guest_ticks_and_freezes_when_paused_or_buffering() {
    let now = Instant::now();
    let mut clock = OverlayClock::default();
    clock.update(10., 2., false, false, 20., now);
    assert_eq!(clock.position_ms(now + Duration::from_millis(500)), 11_000);
    clock.update(11., 2., true, false, 20., now);
    assert_eq!(clock.position_ms(now + Duration::from_secs(5)), 11_000);
    clock.update(11., 2., false, true, 20., now);
    assert_eq!(clock.position_ms(now + Duration::from_secs(5)), 11_000);
    clock.update(19., 2., false, false, 20., now);
    assert_eq!(clock.position_ms(now + Duration::from_secs(5)), 20_000);
}

#[test]
fn submit_rejects_unknown_fields_and_charges_bounded_overlay_bytes() {
    let ledger = Ledger::default();
    let generation = Generation::default();
    let mut bank = OverlayBank::new(ledger.clone(), Id(1), generation, 0);
    let bad_blob = Arc::new(
        Blob::new(
            &ledger,
            "a",
            br#"[{"id":"1","start_ms":"0","duration_ms":"1000","layout":{"kind":"scroll"},"content":{"kind":"text","text":"hi","size":20,"color":[1,1,1,1],"bold":false},"rogue":1}]"#
                .to_vec(),
        )
        .unwrap(),
    );
    assert_eq!(
        bank.submit(CueSubmission {
            owner: "a",
            media: Id(1),
            generation,
            name: "track",
            revision: Id(1),
            blob: &bad_blob,
            append: false,
        }),
        Err(ErrorCode::InvalidArgument)
    );
    let good = blob(&ledger, "a", &[cue(1, 500), cue(2, 1500)]);
    bank.submit(CueSubmission {
        owner: "a",
        media: Id(1),
        generation,
        name: "track",
        revision: Id(1),
        blob: &good,
        append: false,
    })
    .unwrap();
    assert!(ledger.used(Some("a"), Resource::OverlayBytes) > 0);
    bank.revoke("a");
    assert_eq!(ledger.used(Some("a"), Resource::OverlayBytes), 0);
    drop((bad_blob, good, bank));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}

#[test]
fn scrolling_rows_survive_expiry_and_sliding_window_replacement() {
    let ledger = Ledger::default();
    let generation = Generation::default();
    let mut bank = OverlayBank::new(ledger.clone(), Id(1), generation, 30_000);
    let submit = |bank: &mut OverlayBank, cues: &[TimedCue]| {
        bank.submit(CueSubmission {
            owner: "a",
            media: Id(1),
            generation,
            name: "track",
            revision: bank.window().revision,
            blob: &blob(&ledger, "a", cues),
            append: false,
        })
        .unwrap();
    };
    let active = cue(2, 44_500);
    submit(&mut bank, &[cue(1, 44_000), active.clone()]);
    let before = bank.frame(44_990, false, 1.).unwrap();
    assert_ne!(before.cues[0].y, before.cues[1].y);
    let row = before.cues[1].y;
    assert_eq!(bank.frame(45_000, false, 1.).unwrap().cues[0].y, row);
    assert!(bank.advance(Id(1), generation, 45_000).unwrap());
    submit(&mut bank, &[active, cue(3, 45_000)]);
    let after = bank.frame(45_010, false, 1.).unwrap();
    assert_eq!(after.cues[0].y, row);
    assert_ne!(after.cues[1].y, row);
    assert!(after.cues[0].progress > before.cues[1].progress);
}

#[test]
fn scrolling_clock_advances_evenly_through_jittery_video_timestamps() {
    let now = Instant::now();
    let mut clock = OverlayClock::default();
    clock.update(10., 1., false, false, 20., now);
    let mut prev = clock.position_ms(now);
    let mut steps = Vec::new();
    for i in 1..=120 {
        let t = now + Duration::from_secs_f64(i as f64 / 120.);
        if i % 5 == 0 {
            // A 24 Hz native sample can arrive a display frame early or late.
            let error = if i % 10 == 0 { 0.009 } else { -0.009 };
            clock.update(10. + i as f64 / 120. + error, 1., false, false, 20., t);
        }
        let pos = clock.position_ms(t);
        steps.push(pos as i64 - prev as i64);
        prev = pos;
    }
    let range = (*steps.iter().min().unwrap(), *steps.iter().max().unwrap());
    assert!(range.0 >= 8 && range.1 <= 9, "frame steps in ms: {range:?}");
    assert!(prev.abs_diff(11_000) < 10);
    clock.update(3., 1., false, false, 20., now + Duration::from_secs(1));
    assert_eq!(clock.position_ms(now + Duration::from_secs(1)), 3000);
}

#[test]
fn overlay_clock_discards_correction_on_seek_speed_change_and_pause() {
    let now = Instant::now();
    let mut clock = OverlayClock::default();
    clock.update(2., 1., false, false, 20., now);
    let sample = now + Duration::from_millis(250);
    clock.update(2.2, 1., false, false, 20., sample);
    assert_eq!(clock.position_ms(sample), 2250);
    assert_eq!(clock.position_ms(sample + Duration::from_secs(1)), 3200);
    clock.seek();
    assert_eq!(clock.position_ms(sample), 2200);
    clock.update(2.25, 1., false, false, 20., sample);
    assert_eq!(clock.position_ms(sample), 2250);
    clock.update(2.20, 2., false, false, 20., sample);
    assert_eq!(clock.position_ms(sample + Duration::from_millis(250)), 2700);
    clock.update(2.3, 2., true, false, 20., sample);
    assert_eq!(clock.position_ms(sample + Duration::from_millis(250)), 2300);
}

#[test]
fn frame_shares_arc_cue_and_shared_str_zero_copy_and_detects_opaque_text_tracks() {
    let ledger = Ledger::default();
    let generation = Generation::default();
    let mut bank = OverlayBank::new(ledger.clone(), Id(1), generation, 0);

    // 1. Repeated 120 FPS `frame()` steps share the exact `Arc<TimedCue>` and `SharedStr`
    //    heap allocations with zero per-frame deep clones.
    let danmaku: Vec<TimedCue> = (0..256).map(|n| cue(n, 1_000)).collect();
    let danmaku_blob = blob(&ledger, "danmaku-owner", &danmaku);
    bank.submit(CueSubmission {
        owner: "danmaku-owner",
        media: Id(1),
        generation,
        name: "scroll",
        revision: bank.window().revision,
        blob: &danmaku_blob,
        append: false,
    })
    .unwrap();
    let f1 = bank.frame(1_200, false, 1.0).unwrap();
    let f2 = bank.frame(1_208, false, 1.0).unwrap();
    assert_eq!(f1.cues.len(), 256);
    assert_eq!(f2.cues.len(), 256);
    for (c1, c2) in f1.cues.iter().zip(&f2.cues) {
        assert!(Arc::ptr_eq(&c1.cue, &c2.cue));
        assert_eq!(c1.owner.as_str().as_ptr(), c2.owner.as_str().as_ptr());
        assert_eq!(c1.track.as_str().as_ptr(), c2.track.as_str().as_ptr());
    }
    // Dense 256-cue `bg: None` scrolling danmaku must NOT be flagged as an opaque cover!
    assert!(!bank.owner_has_opaque_cover(
        "danmaku-owner",
        1_500,
        &[],
        crate::ui::has_opaque_cover_node_refs,
    ));
    drop((f1, f2));

    // 2. High-coverage `CueContent::Text { bg: Some(Dark) }` track IS flagged as an opaque cover
    //    (including scrolling opaque text curtains sampled at mid-flight!).
    let opaque_text_cues: Vec<TimedCue> = (0..12)
        .map(|row| TimedCue {
            id: format!("curtain.{row}"),
            start_ms: WireU64(2_000),
            duration_ms: WireU64(6_000),
            layout: CueLayout::Positioned {
                x: 0.5,
                y: row as f32 * 0.08,
            },
            content: CueContent::Text {
                text: " ".repeat(48),
                size: 56,
                color: iris_api::Color::White,
                bold: false,
                opacity: Some(0.95),
                bg: Some(iris_api::Color::Dark),
            },
        })
        .collect();
    let curtain_blob = blob(&ledger, "curtain-owner", &opaque_text_cues);
    bank.submit(CueSubmission {
        owner: "curtain-owner",
        media: Id(1),
        generation,
        name: "hijack-text",
        revision: bank.window().revision,
        blob: &curtain_blob,
        append: false,
    })
    .unwrap();
    assert!(bank.owner_has_opaque_cover(
        "curtain-owner",
        0,
        &[],
        crate::ui::has_opaque_cover_node_refs,
    ));

    drop((danmaku_blob, curtain_blob, bank));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
}
